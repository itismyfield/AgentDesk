use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::chat::finish::active_supply::port;
use crate::services::chat::outbound::bot_http::test_outbound;
use crate::services::chat::stop::codex_stop_delivery_test_support::Switch;
use crate::services::chat::stop::{CommandStop, begin_user_stop};
use crate::services::tui_o::writer::actor::Owing;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, Disposition as ResultKind, EffectStep,
};
use poise::serenity_prelude::Http;
use serde_json::{Value, json};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Duration;
use tokio::sync::oneshot;

async fn live(shared: &Arc<SharedData>, channel: u64) -> Value {
    use crate::services::chat::finish::live_turn::read;
    json!(read(shared, channel, None).await.unwrap())
}

#[tokio::test]
async fn a_running_turn_never_shows_the_next_turn_pg() {
    let root = process_root();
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

#[tokio::test]
async fn a_restored_queued_command_remains_pending_until_its_turn_ends_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let live = r3_boot(&root, &authority, &pool, 1);
    let channel = 8289004;
    let path = root.join("runtime/command.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut transcript = File::create(&path).unwrap();
    let source = R3Source {
        origin: R3Source::origin(
            receipt_target(&live, &root, channel).await,
            "claude".into(),
            "native".into(),
            path.clone(),
        ),
        file: file_id(&path),
        offset: 0,
        binding_watermark: None,
    };
    let sent = "[User: 봄 (ID: 7) · aced1234]\n추가\t요청이야.\n답에   공백C완료   한 번만 써 줘.";
    let text =
        "[User: 봄 (ID: 7) · aced1234]\n추가    요청이야.\n답에   공백C완료   한 번만 써 줘.";
    let input = (channel + 1, sent, None);
    let (id, key) = r3_reserve_at(&live, channel, input, "aced1234", &source, false, true).await;
    r3_owners(&live)
        .bind_source(channel, &id, source.clone(), 1)
        .await
        .unwrap();
    r3_keyed(&live, channel, &id, &key).await;
    let owner = active_owner(&live, channel).await;
    let f = receipt_fixture(&owner, &id, &path.with_extension("json")).await;
    for row in [
        user("other", &text.replace("aced1234", "dead5678")),
        answer("other-answer", "another attempt"),
        serde_json::from_str(CLOSE).unwrap(),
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
        json!({"type":"queue-operation", "operation":"enqueue", "sessionId":"native", "content":text}),
        json!({"type":"queue-operation", "operation":"remove", "sessionId":"native", "content":text}),
    ] {
        writeln!(transcript, "{row}").unwrap();
    }
    drop(owner);
    drop(live);
    let shared = r3_boot(&root, &authority, &pool, 2);
    let owner = active_owner(&shared, f.ticket.channel_id).await;
    let cid = ChannelId::new(channel);
    let mailbox = shared.mailbox(cid);
    let persistence = shared.queue_persistence_context(&shared.provider);
    mailbox.v2_ensure_channel(&persistence, cid).await.unwrap();
    owner
        .lock()
        .await
        .recover_no_first_keys(&mailbox)
        .await
        .unwrap();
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
        command(text),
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
    let mut source = source;
    source.offset = transcript.metadata().unwrap().len();
    let idle = sent.replace(" · aced1234", "");
    let (id, key) = reserve_receipt(&shared, channel, channel + 2, &source, &idle, true).await;
    r3_keyed(&shared, channel, &id, &key).await;
    let primary = receipt_fixture(&owner, &id, &path.with_extension("json")).await;
    b2b_active(&primary, &shared).await;
    let recorded = text.replace(" · aced1234", "");
    let pasted = format!("<pasted_content id=\"abcd\">\n{recorded}\n</pasted_content id=\"abcd\">");
    let prompt = user("idle", &pasted);
    let reply = answer("idle-answer", "공백C완료");
    writeln!(transcript, "{prompt}\n{reply}\n{CLOSE}").unwrap();
    native_poll(&mut capture, &shared).await;
    retired(&owner, &id, ResultKind::Executed).await;
    let queue = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(queue["retained_inputs"], json!([]));
    assert_eq!(queue["items"], json!([]));
    assert!(queue["head_injection"].is_null());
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

    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));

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
        let _discord = crate::services::chat::state::test_rest::recording_mock(7000, channel).await;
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

#[tokio::test]
async fn native_completion_persists_confirmed_origins_without_a_projection_pg() {
    let root = process_root();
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
    let root = process_root();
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
    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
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
    let root = process_root();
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
        begin_user_stop(&shared, &ProviderKind::Claude, turn.channel_id, "!stop", 7).await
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

async fn count_statements<T>(future: impl Future<Output = T>) -> (T, u64) {
    use std::sync::atomic::AtomicU64;
    use tracing::{Event, Subscriber, instrument::WithSubscriber as _};
    use tracing_subscriber::{
        Layer,
        filter::filter_fn,
        layer::{Context, SubscriberExt as _},
    };

    #[derive(Clone, Default)]
    struct StatementCount(Arc<AtomicU64>);

    impl<S: Subscriber> Layer<S> for StatementCount {
        fn on_event(&self, _: &Event<'_>, _: Context<'_, S>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let count = StatementCount::default();
    let sql_events = count
        .clone()
        .with_filter(filter_fn(|meta| meta.target() == "sqlx::query"));
    crate::logging::test_capture::pin_callsite_interest();
    let result = future
        .with_subscriber(tracing_subscriber::registry().with(sql_events))
        .await;
    (result, count.0.load(Ordering::Relaxed))
}

#[tokio::test]
async fn an_unfinished_turn_looks_its_session_up_once_and_an_idle_channel_never_pg() {
    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let channel = 940_000_000_009_054;
    running_fixture(&pool, &shared, &rig, channel, "incarnation-1", None).await;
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
        assert_eq!(reads, 1, "running tick {tick}");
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
    use super::terminal::{hosted_row, install_next_execution};
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedRecord, retire_pg,
    };
    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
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
    use super::terminal::{ended_fixture, settled_by_its_writer};
    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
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
    use crate::services::chat::marks::TurnViewDelivery;
    use crate::services::tui_o::writer::binding::ChannelBindingLog;
    use crate::services::turn_orchestrator::native_settlement::{Delivery, DeliveryEvent};
    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let view = &shared.turn_view_reconciler;
    view.record_test_reactions(test_outbound(Arc::new(Http::new(""))));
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
    use crate::services::chat::finish::active_supply::drain_agy_at_boot;
    use crate::services::chat::marks::TurnViewDelivery::{self, Failed, FailedPermanent};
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
            .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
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
    use crate::services::chat::finish::active_supply::resume_at_boot;
    use crate::services::chat::marks::{TurnViewDelivery, TurnViewReconciler};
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

use crate::services::session_host::session_fixture_tests::SessionFixture;
use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};
use std::sync::atomic::Ordering;

async fn codex_primary(
    pool: &sqlx::PgPool,
    root: &Path,
    channel: u64,
) -> (Arc<SharedData>, Fixture, AttemptId, EffectOwner) {
    let shared = codex_shared(pool, root, channel).await;
    let (fixture, id, owner) = registered_primary(&shared, root, channel, "dlg:8705:codex").await;
    (shared, fixture, id, owner)
}

async fn codex_shared(pool: &sqlx::PgPool, root: &Path, channel: u64) -> Arc<SharedData> {
    receipt_boot(pool, root, ProviderKind::Codex, 1, channel).await
}

fn codex_rollout(f: &Fixture) -> (u64, u64) {
    codex_rollout_at(f, 1_796_439_600_250, "codex answer")
}

fn codex_rollout_at(f: &Fixture, started: i64, answer: &str) -> (u64, u64) {
    let source = f.ticket.source.as_ref().unwrap();
    let mut file = File::create(&source.transcript).unwrap();
    let start = codex_prompt(&mut file, &source.session_id, started);
    let end = file.metadata().unwrap().len();
    for row in [
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"one",
            "item":{"type":"CommandExecution","id":"command"},
            "started_at_ms":started + 100,"completed_at_ms":started + 350}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":"answer",
            "phase":"final_answer","content":[{"type":"output_text","text":answer}]}}),
        json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "last_token_usage":{"input_tokens":20,"cached_input_tokens":13,"output_tokens":42}}}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"one"}}),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    (start, end)
}

#[tokio::test]
async fn accepted_stop_needs_idle_and_a_late_receipt_still_wins_once_pg() {
    use crate::services::turn_orchestrator::native_settlement::NativeControlResult::{
        InterruptAccepted, Unconfirmed,
    };
    let root = process_root();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (stop, late) in [
        (InterruptAccepted, false),
        (InterruptAccepted, true),
        (Unconfirmed, false),
    ] {
        let channel = crate::test_support::synthetic_channel_id();
        let _discord = crate::services::chat::state::test_rest::recording_mock(7000, channel).await;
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
async fn scheduled_turn_releases_after_the_provider_submits_the_prompt_pg() {
    scheduled_turn(ProviderKind::Codex, 940_000_000_012_552).await;
    scheduled_turn(ProviderKind::Claude, 940_000_000_012_553).await;
}

async fn scheduled_turn(provider: ProviderKind, channel: u64) {
    use crate::domain::human_input::native_source::Source;
    use crate::services::chat::input::{
        answer_style::build_headless_trigger_context, input_payload::TurnContext,
    };
    use sha2::{Digest, Sha256};
    let root = process_root();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let codex = provider == ProviderKind::Codex;
    let shared = receipt_boot(&pool, &root, provider.clone(), 1, channel).await;
    let path = root.join(format!("runtime/reused-{channel}.jsonl"));
    let mut log = File::create(&path).unwrap();
    if codex {
        start_codex_turn(&mut log, "native", "prior");
        for row in codex_input("prior", "previous")
            .into_iter()
            .chain(codex_reply("prior", "previous answer", "final_answer"))
            .chain([codex_event("task_complete", "prior")])
        {
            writeln!(log, "{row}").unwrap();
        }
    }
    let source = Source {
        origin: Source::origin(
            receipt_target(&shared, &root, channel).await,
            provider.as_str().into(),
            "native".into(),
            path.clone(),
        ),
        file: file_id(&path),
        offset: log.metadata().unwrap().len(),
        binding_watermark: None,
    };
    let source_name = crate::domain::agent_handoff::ROUTINE_SOURCE;
    let mut content = "  leading space\n\n  원문  \n".to_string();
    if !codex {
        content.push('\n');
    }
    let origin = "routine:123:run:456";
    let metadata = json!({"human_input":{"origin_id":origin}});
    let prompt = TurnContext {
        uploads: &[],
        trigger: build_headless_trigger_context(Some(source_name), Some(&metadata)),
        reply: None,
        recent: None,
        knowledge: None,
        author_name: source_name,
        author_id: 1.into(),
        user_input: crate::services::chat::decision_drain::turn_input(&content),
    }
    .build();
    let frame = if codex {
        crate::services::codex_tui::input::submission::owned_prompt_frame(&prompt).unwrap()
    } else {
        prompt
    };
    let message = 10_948_959_568_381_921_679;
    let mut run = b2b_context(channel, message);
    run.provider = provider.clone();
    run.user_text = content;
    run.input_origin_ids.push(origin.into());
    run.session_id = Some("native".into());
    let input = (message, frame.as_str(), Some(run.stored()));
    let (id, key) = r3_reserve_at(&shared, channel, input, "scheduled", &source, true, true).await;
    r3_owners(&shared)
        .bind_source(channel, &id, source.clone(), 1)
        .await
        .unwrap();
    let owner = active_owner(&shared, channel).await;
    let f = receipt_fixture(&owner, &id, &path.with_extension("json")).await;
    let (turn, _) = b2b_active(&f, &shared).await;
    let capture = SupplyCapture::resume_at(
        &f,
        &root.join(format!("writer-{channel}")),
        true,
        source.offset,
        hex::encode(Sha256::digest(std::fs::read(&path).unwrap())),
    );
    let posts = capture.posts.clone();
    let finish = serve_writer(
        channel,
        &shared,
        ShadowProvider::parse(provider.as_str()).unwrap(),
        capture.writer,
        capture.bindings,
    );
    let posted = async |text: &str| {
        poll_within(
            async || {
                let sent = posts.replies(channel);
                sent.iter()
                    .any(|(body, _)| body.contains(text))
                    .then_some(())
                    .ok_or_else(|| format!("{text}: {sent:?}"))
            },
            WAIT_CAP,
            "the answer is posted",
        )
        .await
        .unwrap()
    };
    r3_authorized(&shared, channel, &id, &key).await;
    if codex {
        start_codex_turn(&mut log, "native", "one");
    }
    let mailbox = shared.mailbox(turn.channel_id);
    owner
        .lock()
        .await
        .retain_native_custody(&mailbox, &id)
        .await
        .unwrap();
    if codex {
        for row in codex_input("one", frame.trim())
            .into_iter()
            .chain(codex_reply("one", "working", "commentary"))
        {
            writeln!(log, "{row}").unwrap();
        }
        posted("working").await;
        writeln!(log, "{}", codex_event("task_complete", "other")).unwrap();
        for row in codex_reply("one", "done", "final_answer") {
            writeln!(log, "{row}").unwrap();
        }
        posted("done").await;
        assert!(mailbox.has_active_turn().await.unwrap());
        writeln!(log, "{}", codex_event("task_complete", "one")).unwrap();
    } else {
        let pasted =
            format!("\n\n<pasted_content id=\"abcd\">\n{frame}</pasted_content id=\"abcd\">\n");
        writeln!(log, "{}", user("own", &pasted)).unwrap();
        writeln!(log, "{}", answer("answer", "done")).unwrap();
        writeln!(log, "{CLOSE}").unwrap();
        posted("done").await;
    }
    let released = poll_within(
        async || {
            let current = mailbox.try_snapshot().await.unwrap();
            (!current.holds_input() && current.cancel_token.is_none())
                .then_some(())
                .ok_or_else(|| "input still held".to_owned())
        },
        WAIT_CAP,
        "the completed answer releases the mailbox",
    )
    .await;
    finish().await;
    let saved = receipts(&pool, turn).await;
    pool.close().await;
    db.drop().await;
    assert!(
        released.is_ok(),
        "finished {provider:?} turn still holds input: {saved:?}"
    );
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].1.as_deref(), Some("completed"));
}

#[tokio::test]
async fn codex_answers_reply_to_their_inputs_through_the_running_writer_pg() {
    fn append(path: &Path, rows: impl IntoIterator<Item = Value>) {
        let mut file = File::options().append(true).open(path).unwrap();
        let rows: String = rows.into_iter().map(|row| format!("{row}\n")).collect();
        file.write_all(rows.as_bytes()).unwrap();
    }

    let root = process_root();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let base = 940_000_000_010_907;
    let (shared, ..) = codex_primary(&pool, &root, base).await;
    let mut seen = Vec::new();
    let mut expected = Vec::new();
    for (step, case) in ["continued", "fresh", "thread"].into_iter().enumerate() {
        let channel = base + 100 * (step as u64 + 1);
        crate::services::chat::host_defer_gate::tests::map_channel(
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
            origin: crate::domain::human_input::native_source::Source::origin(
                receipt_target(&shared, &root, channel).await,
                "codex".into(),
                "native".into(),
                path.clone(),
            ),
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
        let steer = "[User: tester (ID: 7)]\n추가\t요청이야.\n답에   공백C완료   한 번만 써 줘.";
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

    let root = process_root();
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
    let root = process_root();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 940_000_000_008_705;
    let (shared, f, _id, owner) = codex_primary(&pool, &root, channel).await;
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
    let (turn, _actor) = b2b_active(&f, &shared).await;
    codex_rollout_at(&f, 1_796_439_600_250, "done");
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
    use super::terminal::{hosted_row, install_next_execution};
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
    r3_reserve_at(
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
        assert!(notices[0].contains("작업이 끝나 답변이 멈췄어요"));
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
    let target = crate::services::chat::marks::TurnViewTarget::intake_user_message(
        ChannelId::new(channel),
        crate::domain::ids::MessageId::new(message),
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
    use crate::services::chat::stop::codex_stop_delivery::{HostedStop, hosted_command_stop};

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = r3_boot(&root, &authority, &pool, 1);
    let http = Arc::new(Http::new(""));
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(http.clone()));

    for (channel, restarted) in [(940_000_000_007_651, false), (940_000_000_007_661, true)] {
        let originals = [channel + 1, channel + 2];
        let path = root.join(format!("runtime/stopped-{channel}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let transcript = path.with_extension("jsonl");
        let mut rows = File::create(&transcript).unwrap();
        let (dev, ino) =
            crate::services::tui_o::shadow::capture::file_identity(&transcript.metadata().unwrap());
        let source = crate::domain::human_input::native_source::Source {
            origin: crate::domain::human_input::native_source::Source::origin(
                receipt_target(&shared, &root, channel).await,
                "claude".into(),
                "native".into(),
                transcript,
            ),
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
                .record_test_reactions(test_outbound(http.clone()));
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
    use crate::services::chat::marks::TurnViewDelivery;
    let root = process_root();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 940_000_000_007_671;
    let (shared, f, id, owner) = codex_primary(&pool, &root, channel).await;
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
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
    let finish_writer = serve_writer(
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
    use crate::services::chat::finish::native_effects::capture_evidence;
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use crate::services::turn_orchestrator::native_settlement::{Receipt, ReceiptKind};
    use sha2::{Digest, Sha256};

    let root = process_root();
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
    let (row, end) = codex_rollout_at(
        &f,
        chrono::Utc::now().timestamp_millis() + 1,
        "codex answer",
    );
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
    shared.native_effects().drive(&owner, &id).await.unwrap();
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
    let nonce = source.target["execution_nonce"].as_str().unwrap();
    let execution = crate::domain::outbound::key::outbound_full_fingerprint(&[nonce]);
    let span = json!({"kind":"task","tool_name":"CommandExecution","is_error":false,
        "span_id":"command","offset_ms":100,"exec_ms":250,"execution_id":execution});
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
    use crate::services::chat::finish::native_effects::capture_evidence;
    use crate::services::chat::runtime_store::durable_probe::{Plan, Step, Watch};
    use crate::services::observability::events::test_capture::capture_async;
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use crate::services::turn_orchestrator::native_settlement::{Receipt, ReceiptKind};
    use sha2::{Digest, Sha256};

    let runtime = crate::config::TestRuntimeRootGuard::with_env_lock();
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
        run.agent_id = crate::services::chat::finish::terminal_handler::native_supply::native_completion::turn_role(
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
            let port = shared.native_effects();
            assert!(port.drive_execution(&owner, &id, ended).await.is_err());
            assert_eq!(failed_ack.count(Step::CreateTemp), 1);
        })
        .await;
        drop(owner);
        stop_shared(shared).await;
        let shared = receipt_boot(&pool, &root, provider.clone(), 3, channel).await;
        let owner = active_owner(&shared, channel).await;
        let ((), replay_events) = capture_async(async {
            let port = shared.native_effects();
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

#[test]
fn a_switch_offers_each_unanswered_post_for_resend_once_pg() {
    notice_case(NoticeCase::Switch);
}

#[test]
fn a_stop_identifies_the_unanswered_joined_post_once_pg() {
    notice_case(NoticeCase::Stop);
}

#[test]
fn stopped_turn_returns_only_unread_joined_posts_in_order_pg() {
    use crate::services::hosted_admission::{Admission, force_for_test};
    crate::config::snapshot_reader_support::isolated(|| {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().canonicalize().unwrap();
        let rig = SessionFixture::start();
        let _registry = rig.register();
        let install = rig.thread_installer();
        let stop = root.join("admission-stop");
        let _admission = force_for_test(Admission::new(true, Some(stop.clone())));
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(move || {
                install();
                std::mem::forget(force_for_test(Admission::new(true, Some(stop.clone()))));
            })
            .build()
            .unwrap()
            .block_on(async {
                for restart in [false, true] {
                    use JoinedGeneration::*;
                    for (provider, generation) in [
                        (ProviderKind::Claude, Generated),
                        (ProviderKind::Claude, Unknown),
                        (ProviderKind::Claude, DuringTool),
                        (ProviderKind::Claude, Completed),
                        (ProviderKind::Claude, NewCall),
                        (ProviderKind::Claude, NoTool),
                        (ProviderKind::Claude, Parallel),
                        (ProviderKind::Claude, BeforeCall),
                        (ProviderKind::Claude, Background),
                        (ProviderKind::Codex, Generated),
                    ] {
                        let db = TestPostgresDb::create().await;
                        let pool = db.connect_and_migrate().await;
                        stopped_joined(&pool, &root, &rig, provider, restart, generation).await;
                        pool.close().await;
                        db.drop().await;
                    }
                }
            });
    });
}

fn bind_channel(channel: u64, provider: &ProviderKind) {
    let name = provider.as_str();
    let mut config = crate::config::Config::default();
    config.agents = serde_yaml::from_str(&format!(
        "[{{id: relay, name: Relay, provider: {name}, channels: {{{name}: '{channel}'}}}}]"
    ))
    .unwrap();
    crate::config_live_reload::install(config);
}

enum JoinedGeneration {
    Generated,
    Unknown,
    DuringTool,
    Completed,
    NewCall,
    NoTool,
    Parallel,
    BeforeCall,
    Background,
}

async fn stopped_joined(
    pool: &sqlx::PgPool,
    root: &Path,
    rig: &SessionFixture,
    provider: ProviderKind,
    restart: bool,
    generation: JoinedGeneration,
) {
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    use crate::services::turn_orchestrator::{
        native_settlement::NativeControlResult::InterruptAccepted,
        queued_head::root_test_support::queue,
    };
    let codex = provider == ProviderKind::Codex;
    let channel = crate::test_support::synthetic_channel_id() * 10;
    bind_channel(channel, &provider);
    let mut shared = receipt_boot(pool, root, provider.clone(), 1, channel).await;
    let discord = MockDiscord::channel_with_first_post_error(channel, false).await;
    let _http = crate::services::chat::state::test_rest::install(discord.http.clone());
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
    let (f, id, owner) = if codex {
        registered_primary(&shared, root, channel, "dlg:stopped").await
    } else {
        let (target, _hosts) = running_fixture(pool, &shared, rig, channel, "fixture", None).await;
        effect_fixture_with_context(
            &shared,
            &root.join(format!("runtime/stop-{channel}.json")),
            channel,
            channel + 1,
            true,
            target,
            Some(b2b_context(channel, channel + 1).stored()),
        )
        .await
    };
    let mut source = f.ticket.source.clone().unwrap();
    let mut file = if codex {
        let mut file = File::create(&source.transcript).unwrap();
        codex_prompt(&mut file, &source.session_id, 1_796_439_600_250);
        file
    } else {
        primary_rows(&f, false)
    };
    use JoinedGeneration::*;
    let mut deferred_call = None;
    let result = |id: &str| {
        json!({"type":"user","sessionId":"native","uuid":format!("result-{id}"),
        "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"ok"}]}})
    };
    if !codex && !matches!(generation, Unknown | NoTool) {
        let mut call = answer("call", "");
        call["message"]["stop_reason"] = json!("tool_use");
        let tool = |id: &str| json!({"type":"tool_use","id":id,"name":"Bash","input":{"command":"python3 work.py"}});
        call["message"]["content"] = if matches!(generation, Parallel) {
            json!([tool("quick"), tool("work")])
        } else {
            json!([tool("work")])
        };
        if matches!(generation, BeforeCall) {
            deferred_call = Some(call);
        } else {
            writeln!(file, "{call}").unwrap();
        }
        if matches!(generation, DuringTool) {
            for kind in ["ai-title", "atis-latch", "data-flow-records"] {
                writeln!(file, "{}", json!({"type":kind,"sessionId":"native"})).unwrap();
            }
        }
        if matches!(generation, Parallel) {
            writeln!(file, "{}", result("quick")).unwrap();
        }
    }
    let quiet = !matches!(generation, Generated | NewCall | Unknown);
    let first = match generation {
        Unknown => "generation unknown",
        Generated => "already read",
        DuringTool => "unread during tool",
        Completed => "joined after result",
        NewCall => "new call after join",
        NoTool => "before the next answer",
        Parallel => "second tool still running",
        BeforeCall => "received before call and joined after",
        Background => "work running in background",
    };
    for (n, body) in [(2, first), (3, "first unread"), (4, "last unread")] {
        if !codex && (n > 3 || (n == 3 && !matches!(generation, NewCall))) {
            break;
        }
        if n == 2 || !codex {
            source.offset = file.metadata().unwrap().len();
        }
        let (attempt, key) =
            reserve_receipt(&shared, channel, channel + n, &source, body, false).await;
        r3_keyed(&shared, channel, &attempt, &key).await;
        if codex {
            for row in codex_input("one", body) {
                writeln!(file, "{row}").unwrap();
            }
            if n == 2 {
                let row = json!({"type":"response_item","payload":{"type":"function_call","call_id":"old","name":"exec_command"}});
                writeln!(file, "{row}").unwrap();
            }
        } else if !matches!(generation, Generated) {
            if matches!(generation, Completed | Background) {
                let mut row = result("work");
                if matches!(generation, Background) {
                    row["toolUseResult"] = json!({"backgroundTaskId":"task"});
                }
                writeln!(file, "{row}").unwrap();
            }
            if deferred_call.is_some() || n == 3 {
                let enqueue = json!({"type":"queue-operation","operation":"enqueue","sessionId":"native","content":body});
                writeln!(file, "{enqueue}").unwrap();
                if let Some(call) = deferred_call.take() {
                    writeln!(file, "{call}").unwrap();
                }
                let remove = json!({"type":"queue-operation","operation":"remove","sessionId":"native","content":body,"reason":"absorbed_mid_turn"});
                let mut cmd = command(body);
                cmd["uuid"] = json!(format!("joined-{n}"));
                writeln!(file, "{remove}\n{cmd}").unwrap();
            } else {
                absorbed_command(&mut file, body);
            }
            match generation {
                DuringTool | Parallel => writeln!(file, "{}", result("work")).unwrap(),
                Unknown => writeln!(file, "{}", result("unmatched")).unwrap(),
                NewCall if n == 2 => {
                    let mut next = answer("next", "");
                    next["message"]["stop_reason"] = json!("tool_use");
                    next["message"]["content"] =
                        json!([{"type":"tool_use","id":"new","name":"Bash","input":{}}]);
                    writeln!(file, "{next}").unwrap();
                }
                _ => {}
            }
        } else {
            busy_rows(&mut file, false, n, body);
        }
    }
    let turn = stop_before_receipt(&shared, &f, &owner, &id, InterruptAccepted).await;
    let mut capture = SupplyCapture::new(&f, &root.join(format!("writer-{channel}")), true);
    native_poll(&mut capture, &shared).await;
    let interrupt = if codex {
        let row = json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"old","output":"ok"}});
        writeln!(file, "{row}").unwrap();
        codex_event("turn_aborted", "one")
    } else {
        user("interrupt", "[Request interrupted by user]")
    };
    writeln!(file, "{interrupt}").unwrap();
    if restart {
        drop(capture);
        drop(owner);
        stop_shared(shared).await;
        shared = receipt_boot(pool, root, provider, 2, channel).await;
        shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
        let restored = active_owner(&shared, channel).await;
        let mailbox = shared.mailbox(turn.channel_id);
        let persistence = shared.queue_persistence_context(&shared.provider);
        mailbox
            .v2_ensure_channel(&persistence, turn.channel_id)
            .await
            .unwrap();
        restored
            .lock()
            .await
            .recover_no_first_keys(&mailbox)
            .await
            .unwrap();
        capture = SupplyCapture::new(&f, &root.join(format!("writer-{channel}-2")), true);
    }
    let mailbox = shared.mailbox(turn.channel_id);
    let expected = if codex {
        vec![
            (channel + 3, "first unread".to_owned()),
            (channel + 4, "last unread".to_owned()),
        ]
    } else if matches!(generation, NewCall) {
        vec![(channel + 3, "first unread".to_owned())]
    } else if quiet {
        vec![(channel + 2, first.to_owned())]
    } else {
        Vec::new()
    };
    poll_within(
        async || {
            native_poll(&mut capture, &shared).await;
            let waiting = queue(&mailbox).await;
            let sent = discord.successful_requests_for(channel);
            let notified = sent.iter().any(|r| r.contains(first) && r.contains("다시 보내기"));
            (waiting == expected && notified != quiet).then_some(()).ok_or_else(|| {
                format!("restart={restart}, input={first}, expected {expected:?}, waiting {waiting:?}, notices {sent:?}")
            })
        },
        WAIT_CAP,
        "only unread inputs return on stop",
    )
    .await
    .unwrap();
    native_poll(&mut capture, &shared).await;
    assert_eq!(queue(&mailbox).await, expected);
    let offers = || {
        let sent = discord.successful_requests_for(channel);
        let offered = sent.iter().filter(|r| {
            r.starts_with("POST ")
                && r.contains(first)
                && r.contains("a2c:")
                && r.contains("다시 보내기")
        });
        (offered.count(), sent)
    };
    let (offered, notices) = offers();
    assert_eq!(offered, usize::from(!quiet), "{notices:?}");
    if codex {
        let (front, followers) = mailbox
            .v2_request(|slot| {
                let queue = slot.as_ref().unwrap();
                Ok((queue.front().unwrap().1, queue.followers()))
            })
            .await
            .unwrap();
        assert_eq!(followers.len(), 1);
        let joined = crate::services::chat::input::dispatch::joined_intervention(
            front,
            &followers,
            (std::time::SystemTime::now(), std::time::Instant::now()),
        );
        assert!(!joined.text.contains("agentdesk.retry-prompt"));
        let (_, rest) = joined.text.split_once("first unread").unwrap();
        assert!(rest.contains("last unread"));
        crate::services::codex_tui::input::plan_prompt_submit(&joined.text).unwrap();
    }
    assert!(
        !discord
            .successful_requests_for(channel)
            .iter()
            .any(|r| r.starts_with("POST ")
                && (r.contains("unread") || r.contains("시작 전에 취소했어요")))
    );
    if matches!(generation, NoTool) {
        poll_within(
            async || {
                native_poll(&mut capture, &shared).await;
                let idle = mailbox.snapshot().await.cancel_token.is_none();
                let ended = receipts(pool, turn).await;
                (idle && !ended.is_empty())
                    .then_some(())
                    .ok_or_else(|| format!("restart={restart}, idle={idle}, ended {ended:?}"))
            },
            WAIT_CAP,
            "the stopped turn ends before its unread input starts",
        )
        .await
        .unwrap();
        source.offset = file.metadata().unwrap().len();
        let context = r3_context(channel, channel + 2, first, &source);
        let input = (channel + 2, first, context);
        let (again, key) =
            r3_reserve_at(&shared, channel, input, "resumed", &source, true, false).await;
        r3_owners(&shared)
            .bind_source(channel, &again, source.clone(), 1)
            .await
            .unwrap();
        r3_keyed(&shared, channel, &again, &key).await;
        let owner = active_owner(&shared, channel).await;
        let resumed = receipt_fixture(
            &owner,
            &again,
            &root.join(format!("resumed-{channel}.json")),
        )
        .await;
        stop_before_receipt(&shared, &resumed, &owner, &again, InterruptAccepted).await;
        let prompt = user("resumed", first);
        let interrupt = user("interrupt-again", "[Request interrupted by user]");
        writeln!(file, "{prompt}\n{interrupt}").unwrap();
        poll_within(
            async || {
                native_poll(&mut capture, &shared).await;
                let (offered, sent) = offers();
                (offered == 1)
                    .then_some(())
                    .ok_or_else(|| format!("restart={restart}, offered {offered}, {sent:?}"))
            },
            WAIT_CAP,
            "an input stopped again after resuming waits for a person",
        )
        .await
        .unwrap();
        native_poll(&mut capture, &shared).await;
        assert!(queue(&mailbox).await.is_empty());
        let (offered, sent) = offers();
        assert_eq!(offered, 1, "{sent:?}");
    }
}

#[test]
fn codex_stop_after_an_answer_identifies_only_the_two_new_posts_pg() {
    notice_case(NoticeCase::CodexStop);
}

#[test]
fn stopping_during_a_resend_identifies_the_inflight_post_once_pg() {
    notice_case(NoticeCase::Inflight);
}

#[test]
fn a_failed_switch_notice_does_not_block_other_posts_and_retries_once_pg() {
    notice_case(NoticeCase::Retry);
}

enum NoticeCase {
    Switch,
    Stop,
    CodexStop,
    Inflight,
    Retry,
}

fn notice_case(case: NoticeCase) {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(switch_notices(case));
    });
}

async fn switch_notices(case: NoticeCase) {
    let codex = matches!(case, NoticeCase::CodexStop);
    let inflight = matches!(case, NoticeCase::Inflight);
    let retry = matches!(case, NoticeCase::Retry);
    let stopped = !matches!(case, NoticeCase::Switch | NoticeCase::Retry);
    use crate::services::chat::finish::active_supply::restart_ended;
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let provider = if codex {
        ProviderKind::Codex
    } else {
        ProviderKind::Claude
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = crate::test_support::synthetic_channel_id() * 10;
    bind_channel(channel, &provider);
    let shared = receipt_boot(&pool, &root, provider, 1, channel).await;
    let (f, _, _owner) = registered_primary(&shared, &root, channel, "dlg:switch").await;
    let _active = b2b_active(&f, &shared).await;
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
    let mut source = f.ticket.source.clone().unwrap();
    let mut file = if codex {
        let mut file = File::create(&source.transcript).unwrap();
        codex_prompt(&mut file, &source.session_id, 1_796_439_600_250);
        for row in codex_reply("one", "first answer", "final_answer") {
            writeln!(file, "{row}").unwrap();
        }
        file
    } else {
        primary_rows(&f, false)
    };
    source.offset = file.metadata().unwrap().len();
    let discord = MockDiscord::channel_with_first_post_error(channel, retry).await;
    let _http = crate::services::chat::state::test_rest::install(discord.http.clone());
    let posts = [(2, "먼저 물어본 글"), (3, "나중에 보낸 글")];
    let pending = &posts[..if stopped && !codex { 1 } else { 2 }];
    for &(n, body) in pending {
        let message = if inflight {
            9_100_000_000_000_000_042
        } else {
            channel + n
        };
        let (id, key) = reserve_receipt(&shared, channel, message, &source, body, false).await;
        if inflight {
            r3_authorized(&shared, channel, &id, &key).await;
        } else {
            r3_keyed(&shared, channel, &id, &key).await;
        }
        busy_rows(&mut file, codex, n, body);
    }
    if stopped {
        let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
        native_poll(&mut capture, &shared).await;
        let interrupt = if codex {
            codex_event("turn_aborted", "one")
        } else {
            user("interrupt", "[Request interrupted by user]")
        };
        writeln!(file, "{interrupt}").unwrap();
        poll_within(
            async || {
                native_poll(&mut capture, &shared).await;
                let sent = discord.successful_requests_for(channel);
                pending
                    .iter()
                    .all(|&(_, body)| {
                        sent.iter()
                            .any(|r| r.starts_with("POST ") && r.contains(body))
                    })
                    .then_some(())
                    .ok_or_else(|| format!("pending interruption notices: {sent:?}"))
            },
            WAIT_CAP,
            "each unanswered post receives its own notice",
        )
        .await
        .unwrap();
        native_poll(&mut capture, &shared).await;
        let sent = discord.successful_requests_for(channel);
        for &(_, body) in pending {
            let notices = sent
                .iter()
                .filter(|r| r.starts_with("POST ") && r.contains(body));
            let posts: Vec<_> = notices.collect();
            assert_eq!(posts.len(), 1, "{sent:?}");
            assert!(
                posts[0].contains("a2c:") && posts[0].contains("다시 보내기"),
                "{sent:?}"
            );
            if inflight {
                assert!(!posts[0].contains("message_reference"), "{sent:?}");
            }
        }
        assert!(
            !sent
                .iter()
                .any(|r| r.starts_with("POST ") && r.contains(FRAME)),
            "{sent:?}"
        );
        pool.close().await;
        db.drop().await;
        return;
    }
    let merged = [(4, "묶인 질문 하나"), (5, "묶인 질문 둘")];
    let ids = merged.map(|(n, _)| channel + n);
    let (id, key) = r3_reserve_merged(
        &shared,
        channel,
        (&ids, "묶인 질문 하나\n묶인 질문 둘", None),
        "joined-posts",
        &source,
        false,
        true,
    )
    .await;
    r3_owners(&shared)
        .bind_source(channel, &id, source.clone(), 1)
        .await
        .unwrap();
    r3_keyed(&shared, channel, &id, &key).await;
    file.write_all(b"{").unwrap();
    let nonce = source.target["execution_nonce"].as_str().unwrap();
    if retry {
        assert!(
            restart_ended(&shared, ChannelId::new(channel), nonce)
                .await
                .is_err()
        );
        let accepted = discord.successful_requests_for(channel);
        assert_eq!(
            accepted.iter().filter(|r| r.starts_with("POST ")).count(),
            4,
            "{accepted:?}"
        );
    }
    for _ in 0..2 {
        await_within(
            restart_ended(&shared, ChannelId::new(channel), nonce),
            WAIT_CAP,
        )
        .await
        .unwrap();
    }
    let sent = discord.successful_requests_for(channel);
    let cards: Vec<_> = sent.iter().filter(|r| r.starts_with("POST ")).collect();
    let expected = [(1, FRAME)]
        .into_iter()
        .chain(posts)
        .chain(merged)
        .collect::<Vec<_>>();
    assert_eq!(cards.len(), expected.len(), "{sent:?}");
    for &(n, body) in &expected {
        let original = (channel + n).to_string();
        let card = cards.iter().find(|r| r.contains(&original)).unwrap();
        assert!(
            card.contains(body) && card.contains("다시 보내기"),
            "{card}"
        );
        assert!(
            expected
                .iter()
                .all(|&(_, other)| other == body || !card.contains(other))
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_switch_tells_a_joined_input_only_when_its_turn_ended_without_an_answer_pg() {
    for (codex, end) in [
        (false, "answered"),
        (false, "interrupted"),
        (false, "refused"),
        (true, "answered"),
        (true, "interrupted"),
        (true, "answered before the next input"),
    ] {
        for received in [true, false] {
            switch_after_the_turn_ended(codex, end, received).await;
        }
    }
}

fn assert_unanswered_posts(sent: &[String], expected: &[u64], case: &str) {
    let posts: Vec<_> = sent
        .iter()
        .filter(|r| r.starts_with("POST ") && r.contains("이 글에 대한 답을 마치지 못했어요"))
        .collect();
    assert_eq!(posts.len(), expected.len(), "{case} {sent:?}");
    for message in expected {
        assert_eq!(
            posts
                .iter()
                .filter(|r| r.contains(&message.to_string()))
                .count(),
            1,
            "{case} {sent:?}"
        );
    }
}

async fn switch_after_the_turn_ended(codex: bool, end: &str, received: bool) {
    use crate::services::chat::finish::active_supply::restart_ended;
    let answered = end.starts_with("answered");
    let case = format!("codex={codex} end={end} received={received}");
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let _log = BindingLogRoot::enter(&root);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = crate::test_support::synthetic_channel_id() * 10;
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
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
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
        (true, "answered before the next input") => {
            for row in codex_reply("one", "the joined answer", "final_answer") {
                writeln!(file, "{row}").unwrap();
            }
            busy_rows(&mut file, codex, 1, "next");
            codex_event("token_count", "one")
        }
        (true, _) => codex_event("turn_aborted", "one"),
    };
    writeln!(file, "{last}").unwrap();
    let discord =
        crate::services::chat::test_fixtures::discord_http::MockDiscord::channel(channel).await;
    let _http = crate::services::chat::state::test_rest::install(discord.http.clone());
    let nonce = source.target["execution_nonce"].as_str().unwrap();
    for _ in 0..2 {
        restart_ended(&shared, ChannelId::new(channel), nonce)
            .await
            .unwrap();
    }
    let expected = if answered {
        vec![]
    } else {
        vec![channel + 1, joined]
    };
    let sent = discord.successful_requests_for(channel);
    assert_unanswered_posts(&sent, &expected, &case);
    if answered {
        retired(&owner, &id, ResultKind::Executed).await;
        reactions_drained(&owner).await;
        let ops = shared.turn_view_reconciler.ops();
        let done = |message: u64| {
            ops.iter()
                .any(|op| op.add && op.emoji == '✅' && op.target.message_id.get() == message)
        };
        assert!(done(joined), "{case}");
        assert!(done(channel + 1), "{case}");
    }
    if end == "answered" {
        retired(&owner, &primary, ResultKind::Executed).await;
        let turn = TurnKey::new(ChannelId::new(channel), channel + 1, 1);
        let saved = receipts(&pool, turn).await;
        let origin = crate::db::turns::discord_delivery_origin(channel, joined);
        assert_eq!(saved.len(), 1, "{case}");
        assert!(saved[0].0.contains(&origin), "{case} {saved:?}");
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
    shared
        .turn_view_reconciler
        .use_test_reaction_http(test_outbound(Arc::new(
            poise::serenity_prelude::HttpBuilder::new("marker-fixture")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        )));
    (gate, server)
}

async fn switch_busy_inputs(codex: bool, crash: bool, torn: bool) {
    use crate::services::chat::finish::active_supply::restart_ended;
    use crate::services::chat::queue::input_owner::restart_seed::{Admitted, PROMPT, Seed, Target};
    use crate::services::chat::runtime_store::{
        allocate_process_generation, set_process_generation_for_tests,
    };
    use crate::services::turn_orchestrator::{
        queued_head::v2::Fault, restart_operation::Operation,
    };
    let runtime = crate::config::TestRuntimeRootGuard::with_env_lock();
    set_process_generation_for_tests(None);
    assert_ne!(allocate_process_generation(), 0);
    let root = runtime.path().canonicalize().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = crate::test_support::synthetic_channel_id() * 10;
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
            .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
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
    let discord =
        crate::services::chat::test_fixtures::discord_http::MockDiscord::channel(channel).await;
    let _http = crate::services::chat::state::test_rest::install(discord.http.clone());
    if crash {
        mailbox
            .v2_request(|slot| {
                slot.as_mut().unwrap().fault = Fault::Before;
                Ok(())
            })
            .await
            .unwrap();
        assert!(restart_ended(&shared, cid, nonce).await.is_err());
        drop(owner);
        drop(mailbox);
        stop_shared(shared).await;
        shared = r3_boot(&root, authority.as_ref().unwrap(), &pool, 2);
        shared
            .turn_view_reconciler
            .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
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
        let settled = restart_ended(&shared, cid, nonce);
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
            vec![channel + 1, channel + 2, channel + 3, channel + 4],
        )
    } else {
        (
            vec![
                (operation.seed_identity().0, PROMPT),
                (channel + 3, "later"),
                (channel + 4, "last"),
            ],
            vec![channel + 1, channel + 2],
        )
    };
    let sent = discord.successful_requests_for(channel);
    assert_unanswered_posts(&sent, &expected_notices, nonce);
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

    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(test_outbound(Arc::new(Http::new(""))));
    let mut counts = Vec::new();
    for (host, channel) in ["herdr_core", "rex"]
        .into_iter()
        .zip((940_000_000_075_830..).step_by(10))
    {
        let mut target = target(&root, &format!("pane-{host}"), &format!("run-{host}"));
        target["host"] = json!(host);
        bound_session_name(&shared, channel, &target).await;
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
