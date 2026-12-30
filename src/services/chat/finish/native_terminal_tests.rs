use super::*;
use crate::services::session_host::{
    HostKind, registry::session_core_rig_tests::FakeCore, session_fixture_tests::SessionFixture,
};
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::writer::{
    actor::native_input::{NativePort, ReceiptReply},
    input_facts::native::{
        Projection, Registration, registrations_fingerprint,
        terminal::{RawWitness, Tail},
    },
    input_notices::NoticeOrigin,
};
use crate::services::turn_orchestrator::native_settlement as settlement;
use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Write};
use std::path::Path;

#[tokio::test]
async fn native_9054_foreign_prompt_cancels_unanswered_input_live_and_after_boot_pg() {
    let meta = serde_json::json!({"type":"user","uuid":"meta","isMeta":true,"sessionId":"native","message":{"content":"<task-notification>done</task-notification>"}});
    let second = serde_json::json!({"type":"user","uuid":"foreign2","sessionId":"native","message":{"content":"두 번째 입력"}});
    let multimodal = serde_json::json!([
        {"type":"text","text":"외부 입력"},
        {"type":"image","source":{"type":"base64","media_type":"image/png","data":"aW1hZ2U="}}
    ]);
    for (channel, foreign, before_reply) in [
        (90540100, "외부 입력".into(), None),
        (90540102, "외부 입력".into(), Some(meta)),
        (90540104, "외부 입력".into(), Some(second)),
        (90540106, multimodal, None),
    ] {
        foreign_prompt_cancels_unanswered_input(channel, foreign, before_reply).await;
    }
}

async fn foreign_prompt_cancels_unanswered_input(
    channel_base: u64,
    foreign_content: serde_json::Value,
    before_reply: Option<serde_json::Value>,
) {
    use serde_json::json;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for boot in [false, true] {
        let channel = channel_base + u64::from(boot);
        let mut shared = r3_boot(&root, &authority, &pool, 1);
        let (f, id, mut owner) = effect_fixture(
            &shared,
            &root.join(format!("runtime/foreign-{channel}.json")),
            channel,
            true,
            effect_target(&root),
        )
        .await;
        let path = &f.ticket.source.as_ref().unwrap().transcript;
        let foreign = json!({"type":"user","uuid":"foreign","sessionId":"native","message":{"content":foreign_content}});
        let assistant = json!({"type":"assistant","uuid":"reply","apiBlockIndex":0,"sessionId":"native","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"foreign reply"}],"stop_reason":"end_turn"}});
        let duration = json!({"type":"system","subtype":"turn_duration","durationMs":1000,"sessionId":"native"});
        let prompts = format!("{OWN_ROW}\n{foreign}\n");
        let own = OWN_ROW.len() as u64 + 1;
        let end = prompts.len() as u64;
        fs::write(path, prompts).unwrap();
        b2b_active(&f, &shared).await;
        exact_member(&owner, &id, &f, own, end).await;
        if boot {
            let mut before = SupplyCapture::new(&f, &root.join(format!("before-{channel}")), true);
            before.poll(&shared).await;
            assert!(
                owner
                    .lock()
                    .await
                    .settlement()
                    .attempt(&id)
                    .unwrap()
                    .phase
                    .barrier()
                    .is_some()
            );
            drop(owner);
            stop_shared(shared).await;
            shared = r3_boot(&root, &authority, &pool, 2);
            owner = effect_owner(&shared, channel).await;
        }
        let mut transcript = File::options().append(true).open(path).unwrap();
        if let Some(row) = &before_reply {
            writeln!(transcript, "{row}").unwrap();
        }
        writeln!(transcript, "{assistant}\n{duration}").unwrap();
        let mut capture = SupplyCapture::new(&f, &root.join(format!("terminal-{channel}")), true);
        let (port, calls) = recording_port(&f, &shared, &capture, None, false);
        capture.sources.offer_native(&port).await;
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls.offers, [Ok(true)]);
            let proof = serde_json::to_value(&calls.proofs[0]).unwrap();
            assert_eq!(proof["closer_range"], json!([own, end]));
            assert_eq!(proof["supersedes"]["interrupt_row"], "foreign");
        }
        assert_retired(&owner, &id, settlement::Disposition::Cancelled).await;
        drop(port);
        stop_shared(shared).await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_terminal_raw_eof_waits_for_the_execution_end_pg() {
    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let channel = 81480482;
    let (f, id, owner) = effect_fixture(
        &shared,
        &root.join("runtime/frames.json"),
        channel,
        true,
        effect_target(&root),
    )
    .await;
    let source = f.ticket.source.as_ref().unwrap();
    std::fs::write(&source.transcript, format!("{OWN_ROW}\n{RAW_TAIL}")).unwrap();
    b2b_active(&f, &shared).await;
    let through = (OWN_ROW.len() + 1) as u64;
    exact_member(&owner, &id, &f, through, through).await;
    let mut capture = SupplyCapture::new(&f, &root.join("terminal-store"), true);
    let port = crate::services::chat::finish::active_supply::port(
        channel,
        shared.clone(),
        capture.bindings.clone(),
    );
    capture.sources.offer_native(&port).await;
    let mailbox = shared.mailbox(ChannelId::new(channel));
    assert_eq!(mailbox.has_active_turn().await, Ok(true));
    fs::OpenOptions::new()
        .append(true)
        .open(&source.transcript)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    capture
        .sources
        .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
        .unwrap();
    capture.sources.tend(&mut capture.writer).unwrap();
    capture.sources.offer_native(&port).await;
    assert_retired(&owner, &id, settlement::Disposition::Executed).await;
    pool.close().await;
    db.drop().await;
}

const CASES: [&str; 5] = ["append", "rewrite", "rename", "digest", "stamp"];
const OWN_ROW: &str =
    r#"{"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}"#;
const RAW_TAIL: &str =
    r#"{"type":"system","subtype":"turn_duration","sessionId":"native","probe":"A"}"#;

pub(super) async fn ended_fixture(
    pool: &sqlx::PgPool,
    shared: &SharedData,
    rig: &SessionFixture,
    channel: u64,
    nonce: &str,
) {
    let _ = running_fixture(pool, shared, rig, channel, nonce, None).await;
    rig.end();
}

struct RawCapture {
    port: NativePort,
    origin: NoticeOrigin,
    observed: Observation,
    ticket: Registration,
    tail: Tail,
}

impl RawCapture {
    async fn new(f: &Fixture, shared: &Arc<SharedData>, root: &Path) -> Self {
        let capture = SupplyCapture::new(f, root, true);
        let source = f.ticket.source.as_ref().unwrap();
        let source = SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        };
        let binding = SourceBinding {
            channel_id: f.ticket.channel_id,
            provider: ShadowProvider::Claude,
            source: source.clone(),
        };
        let tail = capture.sources.raw_tail(&source).unwrap();
        let origin = NoticeOrigin {
            record: crate::services::tui_o::shadow::SourceRange {
                source,
                start: 0,
                end: tail.through,
            },
            logical_session: "fixture-pane".into(),
            binding_seq: 1,
            execution_nonce: NONCE.into(),
        };
        let port = crate::services::chat::finish::active_supply::port(
            f.ticket.channel_id,
            shared.clone(),
            capture.bindings.clone(),
        );
        let snapshot = port.inner.snapshot(origin.clone()).await.unwrap();
        let ticket = snapshot
            .registrations
            .iter()
            .find(|r| r.ticket == f.ticket)
            .unwrap()
            .clone();
        let observed = Observation {
            devices: Vec::new(),
            binding,
            generation: snapshot.generation,
            binding_seq: origin.binding_seq,
            revision: 1,
            through: tail.through,
            registrations_fingerprint: registrations_fingerprint(&snapshot.registrations).unwrap(),
            terminal: None,
            evidence: Vec::new(),
            running: Vec::new(),
            receipts: Vec::new(),
        };
        Self {
            port,
            origin,
            observed,
            ticket,
            tail,
        }
    }

    async fn prove(&self, tail: Tail) -> Result<RawWitness, String> {
        self.port
            .inner
            .terminal(
                self.observed.clone(),
                self.ticket.clone(),
                tail,
                self.origin.clone(),
            )
            .await
    }

    async fn close(&self, raw: RawWitness) -> Observation {
        let snapshot = self.port.inner.snapshot(self.origin.clone()).await.unwrap();
        let projection = Projection::reopen(
            self.observed.binding.clone(),
            self.tail.through,
            &self.tail.prefix_hash,
        )
        .unwrap()
        .1
        .unwrap();
        let analysis = projection
            .analyze_closed(&snapshot.registrations, Some(&raw))
            .unwrap();
        assert_eq!(analysis.evidence.len(), 1, "one original at this EOF");
        Observation {
            devices: Vec::new(),
            evidence: analysis.evidence,
            terminal: Some(raw),
            ..self.observed.clone()
        }
    }
}

fn replace_tail(path: &Path, through: u64) {
    use std::io::{Seek, SeekFrom};
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(through)).unwrap();
    file.write_all(
        br#"{"type":"system","subtype":"turn_duration","sessionId":"native","probe":"B"}"#,
    )
    .unwrap();
    let end = file.stream_position().unwrap();
    file.set_len(end).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(12))
        .unwrap();
}

async fn check_file_change(
    case: &str,
    rig: &SessionFixture,
    f: &Fixture,
    id: &settlement::AttemptId,
    owner: &EffectOwner,
    shared: &Arc<SharedData>,
    root: &Path,
) {
    let source = f.ticket.source.as_ref().unwrap();
    let path = &source.transcript;
    let rows = format!("{OWN_ROW}\n{RAW_TAIL}");
    fs::write(path, &rows).unwrap();
    b2b_active(f, shared).await;
    let through = (OWN_ROW.len() + 1) as u64;
    exact_member(owner, id, f, through, through).await;

    let capture = RawCapture::new(f, shared, &root.join(format!("{case}-old"))).await;
    capture.prove(capture.tail.clone()).await.unwrap();
    let mut stale = capture.tail.clone();
    let mut restore = None;
    let error = match case {
        "append" => {
            fs::OpenOptions::new()
                .append(true)
                .open(path)
                .unwrap()
                .write_all(b" ")
                .unwrap();
            capture.prove(stale).await.unwrap_err()
        }
        "rewrite" => {
            replace_tail(path, stale.through);
            capture.prove(stale).await.unwrap_err()
        }
        "rename" => {
            let saved = path.with_extension("saved");
            fs::rename(path, &saved).unwrap();
            fs::write(path, &rows).unwrap();
            restore = Some(saved);
            capture.prove(stale).await.unwrap_err()
        }
        "digest" => {
            replace_tail(path, stale.through);
            stale.fingerprint = Fingerprint::of(&fs::metadata(path).unwrap()).unwrap();
            capture.prove(stale).await.unwrap_err()
        }
        "stamp" => {
            let file = File::open(path).unwrap();
            rig.core.world().before_read = Some(Box::new(move || {
                file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(13))
                    .unwrap();
            }));
            let result = capture.prove(stale).await;
            rig.core.world().before_read = None;
            result.unwrap_err()
        }
        _ => unreachable!("{case}"),
    };
    let expected = match case {
        "append" | "rewrite" => "native tail differs from the capture",
        "rename" => "path names a different inode",
        "digest" => "native tail changed during its read",
        "stamp" => "native tail changed after its execution ended",
        _ => unreachable!("{case}"),
    };
    assert_eq!(
        error, expected,
        "{case}: one rejected stale or unreadable proof"
    );

    assert!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(id)
            .unwrap()
            .phase
            .unresolved(),
        "{case}: refusal preserves custody"
    );
    if let Some(saved) = restore {
        fs::rename(saved, path).unwrap();
    }
    if case == "append" {
        replace_tail(path, capture.tail.through);
    }

    let fresh = RawCapture::new(f, shared, &root.join(format!("{case}-fresh"))).await;
    let raw = fresh
        .prove(fresh.tail.clone())
        .await
        .unwrap_or_else(|error| panic!("{case}: fresh proof: {error}"));
    let closed = fresh.close(raw.clone()).await;
    assert_eq!(closed.evidence[0].raw.as_ref(), Some(&raw));
    let mut bad = closed.clone();
    bad.evidence[0].raw.as_mut().unwrap().execution_nonce = "another-execution".into();
    assert!(
        fresh
            .port
            .inner
            .offer(bad.clone(), bad, 0, fresh.origin.clone())
            .await
            .is_err(),
        "{case}: a raw closer cannot authorize another incarnation"
    );
    assert!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(id)
            .unwrap()
            .phase
            .unresolved()
    );
    assert!(
        fresh
            .port
            .inner
            .offer(closed.clone(), closed, 0, fresh.origin.clone())
            .await
            .unwrap()
    );
    assert_retired(owner, id, settlement::Disposition::Executed).await;
}

#[tokio::test]
async fn native_8148_terminal_raw_eof_rejects_changed_file_and_reobserves_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;

    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let rig = SessionFixture::start();
    let _registry = rig.register();
    for (index, case) in CASES.into_iter().enumerate() {
        let channel = 81480620 + index as u64;
        let target = effect_target(rig.socket());
        let path = root.join("runtime").join(format!("{case}-history.json"));
        let (f, id, owner) = effect_fixture(&shared, &path, channel, true, target).await;
        ended_fixture(&pool, &shared, &rig, channel, NONCE).await;
        check_file_change(case, &rig, &f, &id, &owner, &shared, &root).await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_claude_exit_mid_turn_posts_its_output_and_one_exit_notice_pg() {
    claude_exit_mid_turn(RowAtNotice::NoRestart, None).await;
    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        claude_exit_mid_turn(RowAtNotice::NoRestart, Some(&FakeCore::start(kind))).await;
    }
}

#[tokio::test]
async fn a_claude_pane_closed_mid_turn_ends_its_turn_and_posts_one_notice_pg() {
    claude_exit_mid_turn(RowAtNotice::PaneClosed, None).await;
}

#[tokio::test]
async fn a_claude_exit_whose_notice_failed_once_settles_and_posts_one_notice_pg() {
    claude_exit_mid_turn(RowAtNotice::SaveFailedOnce, None).await;
}

#[tokio::test]
async fn a_claude_exit_across_a_restart_posts_one_exit_notice_and_no_repeat_pg() {
    claude_exit_mid_turn(RowAtNotice::Bound, None).await;
}

#[tokio::test]
async fn a_claude_exit_whose_row_the_boot_reader_retired_posts_one_notice_pg() {
    claude_exit_mid_turn(RowAtNotice::Retired, None).await;
}

#[tokio::test]
async fn a_claude_exit_whose_row_the_next_input_replaced_posts_one_notice_pg() {
    claude_exit_mid_turn(RowAtNotice::Replaced, None).await;
}

#[derive(Clone, Copy, PartialEq)]
enum RowAtNotice {
    NoRestart,
    PaneClosed,
    SaveFailedOnce,
    Bound,
    Retired,
    Replaced,
}

pub(super) async fn install_next_execution(shared: &SharedData, pool: &sqlx::PgPool, channel: u64) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedRecord, install_pending_pg, test_support,
    };
    let row = hosted_row(shared, pool, channel).await;
    let HostedRecord::Known(ended) = &row.record else {
        panic!("{row:?}")
    };
    let next = test_support::pending(&ended.owner, "next-execution");
    assert_eq!(
        install_pending_pg(pool, &row, next).await,
        Ok(HostedCasOutcome::Written)
    );
}

pub(super) async fn hosted_row(
    shared: &SharedData,
    pool: &sqlx::PgPool,
    channel: u64,
) -> crate::db::dispatched_sessions::hosted_execution::HostedObservation {
    use crate::db::dispatched_sessions::hosted_execution::HostedLookup;
    use crate::services::chat::finish::active_supply::canonical_host;
    match canonical_host(shared, pool, ChannelId::new(channel)).await {
        HostedLookup::Found(row) => row,
        other => panic!("{other:?}"),
    }
}

async fn claude_exit_mid_turn(row: RowAtNotice, core: Option<&FakeCore>) {
    use serde_json::json;
    use std::os::unix::fs::MetadataExt;

    let restarted = matches!(
        row,
        RowAtNotice::Bound | RowAtNotice::Retired | RowAtNotice::Replaced
    );
    let row_ended_first = matches!(row, RowAtNotice::Retired | RowAtNotice::Replaced);
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let dir = root.join("runtime");
    fs::create_dir_all(&dir).unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = r3_boot(&root, &authority, &pool, 1);
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let channel = 94830001;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let (target, _hosts) = running_fixture(&pool, &shared, &rig, channel, &nonce, core).await;

    let transcript = dir.join("mid-turn.jsonl");
    let answer = json!({"type":"assistant","uuid":"answer","sessionId":"native","apiBlockIndex":0,
        "message":{"id":"answer","role":"assistant","model":"claude-sonnet-4-6",
            "usage":{"input_tokens":28000},"content":[{"type":"text","text":"output before the exit"},
            {"type":"tool_use","id":"run","name":"Bash","input":{"command":"sleep 90"}}]}});
    fs::write(&transcript, format!("{OWN_ROW}\n")).unwrap();
    let meta = fs::metadata(&transcript).unwrap();
    let source = crate::domain::human_input::native_source::Source {
        origin: crate::domain::human_input::native_source::Source::origin(
            target,
            "claude".into(),
            "native".into(),
            transcript,
        ),
        file: [meta.dev(), meta.ino()],
        offset: 0,
        binding_watermark: None,
    };
    let (id, key) = r3_reserve(&shared, channel, "mid-turn", &source, true, true).await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners.bind_source(channel, &id, source, 1).await.unwrap();
    let mut owner = r3_channel(&shared, channel).await;
    let ticket = owner.lock().await.native_ticket(&id).unwrap();
    if row == RowAtNotice::PaneClosed {
        use crate::db::dispatched_sessions::hosted_execution::HostedRecord;
        use crate::services::chat::stop::codex_stop_delivery::{
            HostedNotSent, HostedStop, hosted_command_stop,
        };
        use crate::services::chat::stop::codex_stop_delivery_test_support::Switch;
        use crate::services::provider::CancelToken;
        let _switch = Switch::on();
        let HostedRecord::Known(current) = hosted_row(&shared, &pool, channel).await.record else {
            panic!("missing live Claude session")
        };
        let stale = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
            "earlier".into(),
        )));
        stale.prepare_hosted_interrupt(shared.provider.clone(), &current.owner);
        let stop = hosted_command_stop(
            &shared,
            &shared.provider,
            ChannelId::new(channel),
            &stale,
            "!stop",
        )
        .await;
        assert!(
            matches!(stop, Some(HostedStop::Refused(HostedNotSent::Generation))),
            "{stop:?}"
        );
    }
    let f = Fixture {
        history: crate::services::tui_input::human_frame::history::v2::Registry::at(
            dir.join("frames.json"),
        ),
        ticket,
        input: serde_json::Value::Null,
    };
    let (turn, actor) = b2b_active(&f, &shared).await;
    r3_keyed(&shared, channel, &id, &key).await;
    if restarted {
        drop((owner, actor));
        stop_shared(shared).await;
        shared = r3_boot(&root, &authority, &pool, 2);
        owner = r3_channel(&shared, channel).await;
    }
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    capture.poll(&shared).await;

    let writer = (capture.writer, capture.bindings);
    let served = shared.clone();
    let serve = move || {
        let (writer, bindings) = writer;
        serve_writer(channel, &served, ShadowProvider::Claude, writer, bindings)
    };

    let notices = || exit_notices(&pool, channel);
    let log = tempfile::NamedTempFile::new().unwrap();
    let writer = log.reopen().unwrap();
    let logged = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.try_clone().unwrap())
            .finish(),
    );
    let (mut serve, mut finish_writer) = (Some(serve), None);
    if !row_ended_first {
        finish_writer = serve.take().map(|serve| serve());
        crate::services::tui_o::writer::host::drained(channel, WAIT_CAP)
            .await
            .unwrap();
    }
    assert!(notices().await.is_empty(), "a live provider ends no turn");

    let path = &f.ticket.source.as_ref().unwrap().transcript;
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    let missing = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"run",
        "is_error":true,"content":"[Tool call interrupted: the session ended before this call's result was recorded, so its outcome is unknown. Check whether it took effect before relying on it or running it again.]"}]}});
    write!(file, "{answer}\n{missing}\n{{\"type\":\"").unwrap();
    file.write_all(&"한".as_bytes()[..2]).unwrap();
    if row == RowAtNotice::SaveFailedOnce {
        sqlx::raw_sql(
            "CREATE FUNCTION i9054_down() RETURNS trigger LANGUAGE plpgsql AS
                $$ BEGIN RAISE EXCEPTION 'pg down'; END $$;
             CREATE TRIGGER i9054_down BEFORE INSERT ON message_outbox
                FOR EACH ROW EXECUTE FUNCTION i9054_down();",
        )
        .execute(&pool)
        .await
        .unwrap();
    }
    if row == RowAtNotice::PaneClosed {
        rig.end();
    } else {
        exit_provider("claude", &nonce, &dir, &rig, core);
    }
    if row == RowAtNotice::SaveFailedOnce {
        poll_within(
            async || {
                let log = fs::read_to_string(log.path()).unwrap();
                log.contains("pg down").then_some(()).ok_or(log)
            },
            WAIT_CAP,
            "the exit notice fails to save",
        )
        .await
        .unwrap();
        sqlx::raw_sql("DROP TRIGGER i9054_down ON message_outbox")
            .execute(&pool)
            .await
            .unwrap();
    }
    if row_ended_first {
        use crate::services::{hosted_launch::retire::Scope, session_host::registry::retire};
        let ended = hosted_row(&shared, &pool, channel).await;
        retire(&pool, &ended, Scope::Missing).await.unwrap();
    }
    if row == RowAtNotice::Replaced {
        install_next_execution(&shared, &pool, channel).await;
        fs::create_dir_all(crate::services::claude::hosted_turn::hold_path(&nonce).unwrap())
            .unwrap();
    }
    if let Some(serve) = serve.take() {
        finish_writer = Some(serve());
    }
    settled_by_its_writer(&owner, &id).await;
    poll_within(
        async || {
            let posts = capture.posts.to(channel);
            (!posts.is_empty())
                .then_some(())
                .ok_or_else(|| "no output posted".to_owned())
        },
        WAIT_CAP,
        "the ended turn's output is posted",
    )
    .await
    .unwrap();
    drop(logged);
    finish_writer.unwrap()().await;

    let posts = capture.posts.to(channel);
    let shown = notices().await;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_retired(&owner, &id, settlement::Disposition::Cancelled).await;
    if restarted {
        drop(owner);
        stop_shared(shared).await;
        shared = r3_boot(&root, &authority, &pool, 3);
        r3_channel(&shared, channel).await;
        let bindings = Arc::new(
            crate::services::tui_o::writer::binding::ChannelBindingLog::new(
                channel,
                ShadowProvider::Claude,
            ),
        );
        crate::services::chat::finish::active_supply::port(channel, shared.clone(), bindings)
            .inner
            .retry()
            .await;
    }
    let notices = notices().await;
    let log = fs::read_to_string(log.path()).unwrap();
    if row == RowAtNotice::Replaced {
        assert!(
            log.lines().any(|line| line.contains("WARN")
                && line.contains("native execution recovery pending")
                && line.contains("ended execution input hold")),
            "{log}"
        );
    }
    let active = shared.mailbox(turn.channel_id).has_active_turn().await;
    assert_eq!(active, Ok(false), "the exited provider's turn is released");
    if row == RowAtNotice::NoRestart {
        install_next_execution(&shared, &pool, channel).await;
        let mut source = f.ticket.source.clone().unwrap();
        source.target["execution_nonce"] = "next-execution".into();
        let context = r3_context(channel, channel + 2, "next input", &source);
        let input = (channel + 2, "next input", context);
        let (next, key) = r3_reserve_at(&shared, channel, input, "next", &source, true, true).await;
        r3_keyed(&shared, channel, &next, &key).await;
    }
    pool.close().await;
    db.drop().await;
    let exits: Vec<_> = log
        .lines()
        .filter(|line| line.contains("hosted_provider_exit"))
        .collect();
    assert_eq!(exits.len(), 1, "{log}");
    if let Some(rex) = core.filter(|core| core.kind() == HostKind::Rex) {
        assert!(rex.world().sessions[0].destroyed, "a session is left");
    }
    let status = exits[0].contains("exit_code=37");
    assert_eq!(status, row != RowAtNotice::PaneClosed, "{}", exits[0]);
    if !row_ended_first {
        for field in [
            "hosted_event=\"session_ended\"",
            "provider_pid=",
            "provider_start=",
        ] {
            assert!(exits[0].contains(field), "{field}: {}", exits[0]);
        }
    }
    assert_eq!(posts.len(), 2, "{posts:?}");
    assert_eq!(posts[0], "output before the exit");
    if !restarted {
        assert_interrupted(true, &notices[0], &posts[1]);
    }
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("작업이 끝나 답변이 멈췄어요"));
    assert_eq!(
        notices[0].matches("-# 작업 정보 · ").count(),
        usize::from(!restarted),
        "{notices:?}"
    );
    for recovery in ["재시작", "restart", "끝까지 전달하지 못했습니다"] {
        assert!(!notices[0].contains(recovery), "{}", notices[0]);
    }
}

pub(super) async fn settled_by_its_writer(owner: &EffectOwner, id: &settlement::AttemptId) {
    poll_within(
        async || {
            let store = owner.lock().await;
            let phase = &store.settlement().attempt(id).unwrap().phase;
            matches!(phase, settlement::AttemptPhase::Retired { .. })
                .then_some(())
                .ok_or_else(|| format!("unsettled turn: {phase:?}"))
        },
        WAIT_CAP,
        "the ended execution's turn settles without a periodic pass",
    )
    .await
    .unwrap();
}

enum PollFault {
    AppendAfterProof,
    EofRead,
}

async fn check_writer_rejection(fault: PollFault) {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::chat::finish::terminal_handler::native_supply::native_terminal::read_probe::after_next_read;

    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let channel = 81480640;
    let (f, id, owner) = effect_fixture(
        &shared,
        &root.join("runtime/frames.json"),
        channel,
        true,
        effect_target(rig.socket()),
    )
    .await;
    let path = &f.ticket.source.as_ref().unwrap().transcript;
    fs::write(path, format!("{OWN_ROW}\n{RAW_TAIL}")).unwrap();
    ended_fixture(&pool, &shared, &rig, channel, NONCE).await;
    b2b_active(&f, &shared).await;
    let through = (OWN_ROW.len() + 1) as u64;
    exact_member(&owner, &id, &f, through, through).await;

    let reads = std::rc::Rc::new(std::cell::Cell::new(0));
    let (append_path, read_guard) = match fault {
        PollFault::AppendAfterProof => (Some(path.clone()), None),
        PollFault::EofRead => {
            {
                let _unused = after_next_read(|_| panic!("unconsumed probe fired"));
            }
            let calls = reads.clone();
            let guard = after_next_read(move |bytes| {
                calls.set(calls.get() + 1);
                assert_eq!(
                    bytes,
                    RAW_TAIL.as_bytes(),
                    "the bounded read got the whole tail"
                );
                Err(io::Error::other("injected EOF read failure"))
            });
            (None, Some(guard))
        }
    };
    let mut capture = SupplyCapture::new(&f, &root.join("first-store"), true);
    let (port, calls) = recording_port(&f, &shared, &capture, append_path, false);
    capture.sources.offer_native(&port).await;
    {
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls.terminals.len(),
            1,
            "one actual terminal proof attempt"
        );
        match fault {
            PollFault::AppendAfterProof => {
                assert!(calls.terminals[0].is_ok(), "the proof predates the append");
                assert_eq!(
                    calls.offers,
                    [Err("native observation superseded".into())],
                    "the writer must reject its stale terminal proof"
                );
                replace_tail(path, calls.terminals[0].as_ref().unwrap().tail.through);
            }
            PollFault::EofRead => {
                assert_eq!(reads.get(), 1);
                assert_eq!(
                    calls.terminals[0].as_ref().unwrap_err(),
                    "injected EOF read failure",
                    "the terminal port must propagate the bounded read error"
                );
                assert!(
                    calls.offers.is_empty(),
                    "a failed terminal proof must not be offered"
                );
            }
        }
    }
    if let Some(consumed) = read_guard {
        let _pending = after_next_read(|_| panic!("unused successor fired"));
        drop(consumed);
        assert!(
            std::panic::catch_unwind(|| after_next_read(|_| panic!("rejected probe fired")))
                .is_err()
        );
    }
    assert!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&id)
            .unwrap()
            .phase
            .unresolved()
    );

    let mut fresh = SupplyCapture::new(&f, &root.join("fresh-store"), true);
    let (port, calls) = recording_port(&f, &shared, &fresh, None, false);
    fresh.sources.offer_native(&port).await;
    let revision = owner.lock().await.settlement().revision();
    assert_retired(&owner, &id, settlement::Disposition::Executed).await;
    fresh.sources.offer_native(&port).await;
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.terminals.len(), 1);
        assert_eq!(
            calls.offers,
            [Ok(true)],
            "only one actual result offer succeeds"
        );
        assert_eq!(
            calls.proofs[0].raw.as_ref(),
            Some(calls.terminals[0].as_ref().unwrap())
        );
    }
    assert_eq!(owner.lock().await.settlement().revision(), revision);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_terminal_writer_rejects_tail_appended_after_proof_pg() {
    check_writer_rejection(PollFault::AppendAfterProof).await;
}

#[tokio::test]
async fn native_8148_terminal_writer_holds_full_tail_read_failure_pg() {
    check_writer_rejection(PollFault::EofRead).await;
}

pub(super) async fn under_terminal_latch<W>(
    pool: &sqlx::PgPool,
    work: Vec<(TurnKey, W)>,
    submit: impl Fn(W) -> tokio::task::JoinHandle<Result<bool, String>>,
) -> Result<(), String> {
    under_terminal_latch_after(pool, work, submit, || async {}).await
}

async fn under_terminal_latch_after<W, F: Future<Output = ()>>(
    pool: &sqlx::PgPool,
    work: Vec<(TurnKey, W)>,
    submit: impl Fn(W) -> tokio::task::JoinHandle<Result<bool, String>>,
    at_latch: impl FnOnce() -> F,
) -> Result<(), String> {
    use adk_test_support::test_support::wait::await_within;
    let turn =
        |key: &TurnKey| crate::db::turns::discord_turn_id(key.channel_id.get(), key.user_msg_id);
    let mut latch = pool.begin().await.unwrap();
    sqlx::query(
    "INSERT INTO turns (turn_id, channel_id, started_at, finished_at) VALUES ($1, $2, NOW(), NOW())",
)
.bind(turn(&work[0].0))
.bind(work[0].0.channel_id.get().to_string())
.execute(&mut *latch)
.await
.unwrap();
    let mut work = work.into_iter();
    let a = submit(work.next().unwrap().1);
    poll_within(
        async || {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()
             AND wait_event_type = 'Lock' AND query LIKE 'INSERT INTO turns%'",
            )
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;
            (waiting > 0)
                .then_some(())
                .ok_or_else(|| "A has not reached its terminal receipt write".to_string())
        },
        WAIT_CAP,
        "A's terminal receipt DB latch",
    )
    .await
    .unwrap();
    at_latch().await;
    let others: Vec<_> = work.map(|(key, cleanup)| (key, submit(cleanup))).collect();
    let held = poll_within(
        async || {
            let pending: Vec<u64> = others
                .iter()
                .filter(|(_, task)| !task.is_finished())
                .map(|(key, _)| key.channel_id.get())
                .collect();
            if pending.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "native cleanups pending behind A's DB write: {pending:?}"
                ))
            }
        },
        WAIT_CAP,
        "independent native settlement under A's DB latch",
    )
    .await;
    let committed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turns WHERE turn_id = ANY($1) AND terminal_outcome IS NOT NULL",
    )
    .bind(others.iter().map(|(key, _)| turn(key)).collect::<Vec<_>>())
    .fetch_one(pool)
    .await
    .unwrap();
    latch.rollback().await.unwrap();
    let a = await_within(a, WAIT_CAP).await.unwrap();
    let mut after = Vec::new();
    for (key, task) in others {
        after.push((
            key.channel_id.get(),
            await_within(task, WAIT_CAP).await.unwrap(),
        ));
    }
    assert_eq!(
        a,
        Ok(true),
        "setup: A's cleanup failed after its DB latch opened"
    );
    assert!(
        after.iter().all(|(_, result)| *result == Ok(true)),
        "setup: a cleanup failed after A's DB latch opened: {after:?}"
    );

    (held.is_ok() && committed == 2).then_some(()).ok_or_else(|| format!(
        "A's DB wait held the finalizer: {held:?}; receipts committed meanwhile: {committed}/2"
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_effects_db_wait_and_late_ack_isolated_pg() {
    use crate::db::dispatched_sessions::{
        hosted_execution::{HostedExecution, HostedOwner, SourceRef},
        rotation_selector::{SelectorClear, capture_selector_pg, clear_selector_pg},
    };
    use crate::services::turn_orchestrator::native_settlement::{
        EffectClaim, EffectConfirmation, Refusal, StoreError,
    };
    let runtime = crate::config::TestRuntimeRootGuard::with_env_lock();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let initial_channel = 9054200;
    let channel_id = initial_channel.to_string();
    let logical = format!("claude/{}/{channel_id}", shared.token_hash);
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: shared.token_hash.clone(),
        channel_id: channel_id.clone(),
        logical_key: logical.clone(),
        owner_node: "fixture-node".into(),
        runtime_root: runtime.path().display().to_string(),
    };
    let hosted = |nonce: &str| {
        serde_json::to_value(HostedExecution::pending(
            owner.clone(),
            nonce.into(),
            SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: owner.channel_id.clone(),
                provider: owner.provider.clone(),
                logical_key: owner.logical_key.clone(),
                execution_nonce: nonce.into(),
                initial_source: None,
                baseline_event_seq: None,
            },
        ))
        .unwrap()
    };
    let selector_row: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash,
          channel_id, hosted_execution, claude_session_id, raw_provider_session_id, claude_session_id_recorded_at)
         VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4, 'original-selector', 'original-selector', NOW()) RETURNING id",
    )
    .bind(&logical)
    .bind(&shared.token_hash)
    .bind(&channel_id)
    .bind(hosted("incarnation-1"))
    .fetch_one(&pool)
    .await
    .unwrap();
    let selector = capture_selector_pg(
        &pool,
        selector_row,
        "claude",
        &shared.token_hash,
        &channel_id,
        Some(("incarnation-1", None)),
    )
    .await
    .unwrap()
    .unwrap();
    let queued_id = initial_channel + 10;
    let mut before = shared.turn_completion_events.subscribe();
    let mut work = Vec::new();
    for channel in initial_channel..initial_channel + 3 {
        let (f, id, owner) = effect_fixture(
            &shared,
            &root.join(format!("runtime/{channel}.json")),
            channel,
            true,
            effect_target(&root),
        )
        .await;
        let (key, _) = b2b_active(&f, &shared).await;
        commit_fixture_effect(
            &pool,
            &owner,
            &id,
            &f,
            Some("original reply"),
            Disposition::Executed,
        )
        .await;
        let claim = owner.lock().await.claim_effect(&id).await.unwrap().unwrap();
        work.push((key, (owner, id, claim)));
    }
    let successor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "successor".into(),
    )));
    let run = |(owner, id, old_ack): (EffectOwner, settlement::AttemptId, EffectClaim)| {
        let shared = shared.clone();
        tokio::spawn(async move {
            assert!(shared.native_effects().drive(&owner, &id).await?);
            let mut store = owner.lock().await;
            let revision = store.settlement().revision();
            assert_eq!(
                store.ack_effect(old_ack, EffectConfirmation::Done).await,
                Err(StoreError::Refused(Refusal::EffectMismatch))
            );
            assert_eq!(store.settlement().revision(), revision);
            Ok(true)
        })
    };
    let blocked_events = &mut before;
    let at_latch_pool = &pool;
    let at_latch_shared = &shared;
    let at_latch_actor = successor.clone();
    let successor_host = hosted("successor-execution");
    let isolated = under_terminal_latch_after(&pool, work, run, || async move {
        assert!(
            blocked_events.try_recv().is_err(),
            "no early logical wake while A's receipt is pending"
        );
        sqlx::query(
            "UPDATE sessions SET hosted_execution = $2, claude_session_id = 'successor-selector',
             raw_provider_session_id = 'successor-selector', claude_session_id_recorded_at = NOW()
             WHERE id = $1",
        )
        .bind(selector_row)
        .bind(successor_host)
        .execute(at_latch_pool)
        .await
        .unwrap();
        let mailbox = at_latch_shared.mailbox(ChannelId::new(initial_channel));
        mailbox
            .restore_active_turn(
                at_latch_actor,
                crate::domain::ids::UserId::new(7),
                crate::domain::ids::MessageId::new(initial_channel + 1),
            )
            .await;
        enqueue_waiting(at_latch_shared, initial_channel, queued_id).await;
    })
    .await;
    let snapshot = shared
        .mailbox(ChannelId::new(initial_channel))
        .snapshot()
        .await;
    assert!(Arc::ptr_eq(
        &successor,
        snapshot.cancel_token.as_ref().unwrap()
    ));
    assert_eq!(
        waiting_originals(&shared, initial_channel).await,
        std::collections::BTreeSet::from([queued_id])
    );
    let read_selector = || {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT jsonb_build_array(claude_session_id, raw_provider_session_id,
          claude_session_id_recorded_at, provider_resume_fence, hosted_execution)
         FROM sessions WHERE id = $1",
        )
        .bind(selector_row)
        .fetch_one(&pool)
    };
    let before_clear = read_selector().await.unwrap();
    assert_eq!(before_clear[0], "successor-selector");
    assert_eq!(before_clear[4]["execution_nonce"], "successor-execution");
    assert_eq!(
        clear_selector_pg(&pool, &selector, uuid::Uuid::new_v4())
            .await
            .unwrap(),
        SelectorClear::Superseded,
    );
    assert_eq!(read_selector().await.unwrap(), before_clear);
    let latest = capture_selector_pg(
        &pool,
        selector_row,
        "claude",
        &shared.token_hash,
        &channel_id,
        Some(("successor-execution", Some("bound-successor"))),
    )
    .await
    .unwrap()
    .unwrap();
    let change_selector = |selector: &'static str| {
        sqlx::query("UPDATE sessions SET claude_session_id = $2, raw_provider_session_id = $2, claude_session_id_recorded_at = NOW() WHERE id = $1")
            .bind(selector_row).bind(selector).execute(&pool)
    };
    change_selector("unproven-successor").await.unwrap();
    assert_eq!(
        clear_selector_pg(&pool, &latest, uuid::Uuid::new_v4())
            .await
            .unwrap(),
        SelectorClear::Changed
    );
    assert_eq!(read_selector().await.unwrap()[0], "unproven-successor");
    change_selector("bound-successor").await.unwrap();
    let request = uuid::Uuid::new_v4();
    for _ in 0..2 {
        assert_eq!(
            clear_selector_pg(&pool, &latest, request).await.unwrap(),
            SelectorClear::Cleared
        );
    }
    let (generation, boundary): (i64, chrono::DateTime<chrono::Utc>) = sqlx::query_as("SELECT clear_generation, cleared_at FROM channel_session_clear_boundaries WHERE channel_id = $1").bind(&channel_id).fetch_one(&pool).await.unwrap();
    assert_eq!(generation, 1);
    assert!(
        !crate::db::dispatched_sessions::rotation_selector::store_provider_selector_pg(
            &pool,
            &logical,
            "late-selector",
            &channel_id,
            boundary
        )
        .await
        .unwrap()
    );
    assert!(read_selector().await.unwrap()[0].is_null());
    let mut wakes: Vec<_> = std::iter::from_fn(|| before.try_recv().ok())
        .filter(|event| event.queue_is_eligible())
        .map(|event| event.channel_id.get())
        .collect();
    wakes.sort_unstable();
    assert_eq!(wakes, [initial_channel + 1, initial_channel + 2]);
    isolated.unwrap();
    stop_shared(shared).await;
    let reboot = r3_boot(&root, &authority, &pool, 2);
    for channel in initial_channel..initial_channel + 3 {
        let owner = effect_owner(&reboot, channel).await;
        let id = settlement::AttemptId {
            namespace: format!("claude/{}", reboot.token_hash),
            key: format!("effect-{channel}"),
        };
        assert_retired(&owner, &id, settlement::Disposition::Executed).await;
    }
    assert_eq!(
        waiting_originals(&reboot, initial_channel).await,
        std::collections::BTreeSet::from([queued_id])
    );
    drop(reboot);
    drop(authority);
    replay_released_leases(&pool).await;
    drop(runtime);
    pool.close().await;
    db.drop().await;
}

async fn enqueue_waiting(shared: &SharedData, channel: u64, message: u64) {
    let item: crate::services::turn_orchestrator::PendingQueueItem =
        serde_json::from_value(serde_json::json!({
            "author_id": 7, "message_id": message, "channel_id": channel,
            "text": "successor input remains queued", "queued_generation": 1
        }))
        .unwrap();
    assert!(
        shared
            .mailbox(ChannelId::new(channel))
            .v2_request(move |slot| { slot.as_mut().unwrap().enqueue(&item).map_err(String::from) })
            .await
            .unwrap()
    );
}

async fn waiting_originals(shared: &SharedData, channel: u64) -> std::collections::BTreeSet<u64> {
    let channel = ChannelId::new(channel);
    let persistence = crate::services::chat::queue_dispatch::persistence_context(
        shared,
        &ProviderKind::Claude,
        channel,
    );
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .unwrap()
                .capture_native_clear(&persistence, channel, |_| false)
                .map(|(q, _)| q.originals())
        })
        .await
        .unwrap()
}

async fn confirm_step(
    owner: &EffectOwner,
    id: &settlement::AttemptId,
    confirmation: settlement::EffectConfirmation,
) -> Result<(), settlement::StoreError> {
    let mut store = owner.lock().await;
    let claim = store.claim_effect(id).await?.unwrap();
    store.ack_effect(claim, confirmation).await
}

async fn replay_released_leases(pool: &sqlx::PgPool) {
    use crate::domain::ids::{MessageId, UserId};
    use crate::services::chat::{
        queue_persistence_context,
        runtime_store::durable_probe::{Plan, Step, Watch},
    };
    use crate::services::turn_orchestrator::native_settlement::{EffectConfirmation, EffectStep};
    use std::sync::atomic::Ordering;

    for (index, case) in [
        "persistence",
        "restart",
        "restored",
        "later-release",
        "large",
    ]
    .into_iter()
    .enumerate()
    {
        let runtime = tempfile::tempdir().unwrap();
        let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            runtime.path(),
        );
        let root = runtime.path().canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let channel = 9054300 + index as u64;
        let mut shared = r3_boot(&root, &authority, pool, 1);
        let (f, id, mut owner) = effect_fixture(
            &shared,
            &root.join(format!("runtime/{channel}.json")),
            channel,
            true,
            effect_target(&root),
        )
        .await;
        let (key, actor) = b2b_active(&f, &shared).await;
        let large = (case == "large").then(|| "x".repeat(17 * 1024 * 1024));
        let disposition = if large.is_some() {
            Disposition::Executed
        } else {
            Disposition::Cancelled
        };
        commit_fixture_effect(pool, &owner, &id, &f, large.as_deref(), disposition).await;
        if case != "large" {
            confirm_step(&owner, &id, EffectConfirmation::Done)
                .await
                .unwrap();
        }
        let snapshot = root
            .join("runtime/native-settlement")
            .join(id.namespace.replace('/', "~"))
            .join(format!("{channel}.json"));
        if case == "restart" {
            let revision = owner.lock().await.settlement().revision();
            let failed_ack = Watch::new(
                &snapshot,
                Plan {
                    fail: vec![Step::CreateTemp],
                    ..Default::default()
                },
            );
            let projected = EffectConfirmation::ProjectionRetired;
            assert!(confirm_step(&owner, &id, projected).await.is_err());
            assert_eq!(failed_ack.count(Step::CreateTemp), 1);
            assert_eq!(owner.lock().await.settlement().revision(), revision);
            drop(failed_ack);
            drop(owner);
            drop(shared);
            shared = r3_boot(&root, &authority, pool, 1);
            owner = effect_owner(&shared, channel).await;
        }
        if case != "large" {
            confirm_step(&owner, &id, EffectConfirmation::ProjectionRetired)
                .await
                .unwrap();
        }
        assert!(
            !owner
                .lock()
                .await
                .claim_effect(&id)
                .await
                .unwrap()
                .unwrap()
                .superseded()
        );
        let persistence = queue_persistence_context(&shared, &ProviderKind::Claude, key.channel_id);
        if matches!(case, "persistence" | "later-release" | "large") {
            let waiting = channel + 2;
            enqueue_waiting(&shared, channel, waiting).await;
            let (queue, _) =
                crate::services::turn_orchestrator::v2_queue(&persistence, key.channel_id).unwrap();
            let port = shared.native_effects();
            if case != "large" {
                let failure_path = if case == "persistence" {
                    &queue
                } else {
                    &snapshot
                };
                let fail = Watch::new(
                    failure_path,
                    Plan {
                        fail: vec![Step::CreateTemp],
                        ..Default::default()
                    },
                );
                assert!(port.drive(&owner, &id).await.is_err());
                assert_eq!(fail.count(Step::CreateTemp), 1);
                let mailbox = shared.mailbox(key.channel_id);
                if case == "persistence" {
                    let active = mailbox.snapshot().await.cancel_token.unwrap();
                    assert!(Arc::ptr_eq(&active, &actor));
                    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
                } else {
                    assert!(actor.is_completion_cleanup());
                    assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
                    assert!(mailbox.snapshot().await.cancel_token.is_none());
                    mailbox
                        .restore_active_turn(
                            Arc::new(CancelToken::from_persisted_turn_nonce(Some("later".into()))),
                            UserId::new(8),
                            MessageId::new(channel + 5),
                        )
                        .await;
                    assert!(
                        mailbox
                            .finish_turn_if_matches_episode_and_actor_started_before(
                                MessageId::new(channel + 5),
                                Some("later".into()),
                                std::time::Instant::now(),
                                None,
                                persistence.clone(),
                            )
                            .await
                            .removed_token
                            .is_some()
                    );
                }
                assert_eq!(
                    owner
                        .lock()
                        .await
                        .claim_effect(&id)
                        .await
                        .unwrap()
                        .unwrap()
                        .step(),
                    EffectStep::ReleaseLease
                );
            }
            assert_eq!(
                waiting_originals(&shared, channel).await,
                std::collections::BTreeSet::from([waiting])
            );
            assert!(port.drive(&owner, &id).await.unwrap());
            assert_retired(
                &owner,
                &id,
                if case == "large" {
                    settlement::Disposition::Executed
                } else {
                    settlement::Disposition::Cancelled
                },
            )
            .await;
            assert_eq!(
                waiting_originals(&shared, channel).await,
                std::collections::BTreeSet::from([waiting])
            );
            assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
            continue;
        }
        let mut absent = b2b_shared(Some(pool.clone()));
        for generation in [0, 1] {
            Arc::get_mut(&mut absent)
                .unwrap()
                .restart
                .current_generation = generation;
            let port = absent.native_effects();
            assert!(port.drive(&owner, &id).await.is_err());
        }
        drop(owner);
        drop(shared);
        shared = r3_boot(&root, &authority, pool, 2);
        owner = effect_owner(&shared, channel).await;
        if case == "restored" {
            shared
                .mailbox(key.channel_id)
                .v2_ensure_channel(&persistence, key.channel_id)
                .await
                .unwrap();
            b2b_active(&f, &shared).await;
        }
        let port = shared.native_effects();
        assert!(port.drive(&owner, &id).await.unwrap());
        assert_retired(&owner, &id, settlement::Disposition::Cancelled).await;
        assert!(
            shared
                .mailbox(key.channel_id)
                .snapshot()
                .await
                .cancel_token
                .is_none()
        );
        assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn native_9054_withdrawal_notice_expiry_uses_only_discord_snowflakes() {
    use crate::services::chat::finish::terminal_handler::withdrawal_notice_expired;

    let created_ms = 1_800_000_000_000_i64;
    let message_id = ((created_ms - 1_420_070_400_000) as u64) << 22 | 19;
    for (now_ms, expired) in [
        (created_ms - 1, false),
        (created_ms + 86_399_999, false),
        (created_ms + 86_400_000, false),
        (created_ms + 86_400_001, true),
        (i64::MIN, false),
        (i64::MAX, true),
    ] {
        assert_eq!(withdrawal_notice_expired(message_id, now_ms), expired);
    }
    for synthetic in [
        0,
        41,
        crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE,
        u64::MAX,
    ] {
        assert!(!withdrawal_notice_expired(synthetic, i64::MAX));
    }
}

#[tokio::test]
async fn native_9054_expired_withdrawals_complete_without_outbox_pg() {
    use super::native_receipt_tests::{note_accepted, shows_stopped};
    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared.turn_view_reconciler.record_test_reactions(
        crate::services::chat::outbound::bot_http::test_outbound(Arc::new(
            poise::serenity_prelude::Http::new(""),
        )),
    );
    let now_ms = chrono::Utc::now().timestamp_millis();
    for (index, age_ms) in [21 * 86_400_000, 1_000].into_iter().enumerate() {
        let channel = 9054400 + index as u64;
        let message = ((now_ms - age_ms - 1_420_070_400_000) as u64) << 22 | 19;
        let target = effect_target(&root);
        bound_session_name(&shared, channel, &target).await;
        let (f, id, owner) = effect_fixture_at(
            &shared,
            &root.join(format!("runtime/withdraw-{channel}.json")),
            channel,
            message,
            true,
            target,
        )
        .await;
        b2b_active(&f, &shared).await;
        note_accepted(&shared, channel, message).await;
        supply_rows(&f, true, true);
        let mut capture = SupplyCapture::new(&f, &root.join(format!("withdraw-{channel}")), true);
        capture.poll(&shared).await;
        capture.poll(&shared).await;
        assert_retired(&owner, &id, settlement::Disposition::Withdrawn).await;
        shows_stopped(&shared, channel, message).await;
        let notices: Vec<String> = sqlx::query_scalar(
            "SELECT content FROM message_outbox WHERE target=$1 AND source='retained_input_notice'",
        )
        .bind(format!("channel:{channel}"))
        .fetch_all(&pool)
        .await
        .unwrap();
        if index == 0 {
            assert!(notices.is_empty());
        } else {
            assert_eq!(notices, ["입력이 실행 전에 철회되었습니다."]);
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn an_ended_input_offers_no_receipt_and_never_holds_the_next_one_pg() {
    use crate::services::tui_o::writer::binding::{BindingRecord, BindingTarget};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let channel = 84_680_047;
    let frames = root.join("runtime/moved.json");
    let target = effect_target(&root);
    bound_session_name(&shared, channel, &target).await;
    let (f, ended, owner) = effect_fixture(&shared, &frames, channel, false, target).await;
    let row = |id: &str, text: &str| {
        format!(
            "{}\n",
            serde_json::json!({"type":"user","uuid":id,"message":{"content":text}})
        )
    };
    let mut source = f.ticket.source.clone().unwrap();
    let own = row("own", "한국어 원본 입력");
    fs::write(&source.transcript, &own).unwrap();
    source.offset = own.len() as u64;
    let input = (channel + 2, "next input", None);
    let (next, key) = r3_reserve_at(&shared, channel, input, "next", &source, false, true).await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source(channel, &next, source.clone(), 1)
        .await
        .unwrap();
    r3_keyed(&shared, channel, &next, &key).await;
    commit_cancel(&shared, channel, &ended).await;
    fs::write(&source.transcript, own + &row("next", "next input")).unwrap();

    let offered = async |capture: &mut SupplyCapture, shared: &Arc<SharedData>| {
        let (port, calls) = recording_port(&f, shared, capture, None, false);
        for _ in 0..2 {
            capture.sources.follow(&mut capture.writer).unwrap();
            capture
                .sources
                .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
                .unwrap();
            capture.sources.tend(&mut capture.writer).unwrap();
            capture.sources.offer_native(&port).await;
        }
        std::mem::take(&mut calls.lock().unwrap().receipts)
    };
    let mut capture = SupplyCapture::new(&f, &root.join("moved-store"), true);
    assert_eq!(
        offered(&mut capture, &shared).await,
        [Ok(ReceiptReply::Recorded)],
        "only the next input's receipt is offered"
    );
    assert!(matches!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&next)
            .unwrap()
            .phase,
        settlement::AttemptPhase::Receipted { .. }
    ));
    commit_cancel(&shared, channel, &next).await;

    let moved = root.join("runtime/next.jsonl");
    fs::write(&moved, row("moved", "moved input")).unwrap();
    let moved =
        crate::services::tui_o::shadow::binding_reader::source_id_for("next", &moved).unwrap();
    let mut pending = capture.bindings.events.lock().unwrap()[0].clone();
    let BindingRecord::Bound { old, new, .. } = &mut pending.record else {
        panic!("the first event binds the old source");
    };
    let waiting = BindingTarget::Pending {
        payload_session_id: moved.session_id.clone(),
        payload_transcript_path: moved.path.clone(),
    };
    let BindingTarget::Source(left) = std::mem::replace(new, waiting) else {
        panic!("the first event names the old source");
    };
    *old = Some(left);
    pending.seq = 2;
    let mut resolved = pending.clone();
    resolved.seq = 3;
    resolved.record = BindingRecord::Resolved {
        resolves_seq: 2,
        source: moved,
    };
    for event in [pending, resolved] {
        let seq = event.seq;
        capture.bindings.events.lock().unwrap().push(event);
        capture.bindings.notice.send_replace(seq);
        let replies = offered(&mut capture, &shared).await;
        assert!(replies.is_empty(), "binding {seq}: {replies:?}");
    }
    assert!(
        !capture.sources.native_state().1,
        "the left source is quiet"
    );
    let events = capture.bindings.events.lock().unwrap().clone();
    drop((capture, owner));
    stop_shared(shared).await;

    let shared = r3_boot(&root, &authority, &pool, 2);
    let mut capture = SupplyCapture::new(&f, &root.join("booted-store"), true);
    *capture.bindings.events.lock().unwrap() = events;
    capture.bindings.notice.send_replace(3);
    let replies = offered(&mut capture, &shared).await;
    let retrying = capture.sources.native_state().1;
    assert_eq!((replies, retrying), (Vec::new(), false), "after a reboot");
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_stopped_input_seen_twice_never_holds_the_next_one_pg() {
    use serde_json::json;
    let root = process_root();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let channel = 84_680_049;
    let frames = root.join("runtime/stopped.json");
    let target = effect_target(&root);
    bound_session_name(&shared, channel, &target).await;
    let (f, stopped, owner) = effect_fixture(&shared, &frames, channel, true, target).await;
    b2b_active(&f, &shared).await;
    let mut source = f.ticket.source.clone().unwrap();
    let user = |id: &str, text: &str| json!({"type":"user","uuid":id,"sessionId":"native","message":{"content":text}});
    let prompts = format!("{OWN_ROW}\n{}\n", user("foreign", "외부 입력"));
    fs::write(&source.transcript, &prompts).unwrap();
    let through = prompts.len() as u64;
    exact_member(&owner, &stopped, &f, OWN_ROW.len() as u64 + 1, through).await;
    let mut capture = SupplyCapture::new(&f, &root.join("stopped-store"), true);
    capture.poll(&shared).await;
    let phase = async |id: &settlement::AttemptId| {
        let store = owner.lock().await;
        store.settlement().attempt(id).unwrap().phase.clone()
    };
    assert!(phase(&stopped).await.barrier().is_some());

    source.offset = through;
    let input = (channel + 2, "next input", None);
    let (next, key) = r3_reserve_at(&shared, channel, input, "next", &source, false, true).await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source(channel, &next, source.clone(), 1)
        .await
        .unwrap();
    r3_keyed(&shared, channel, &next, &key).await;
    let again = json!({"type":"attachment","uuid":"own-command","sessionId":"native","attachment":{
        "type":"queued_command","prompt":"한국어 원본 입력","commandMode":"prompt","origin":{"kind":"human"}
    }});
    let mut transcript = File::options()
        .append(true)
        .open(&source.transcript)
        .unwrap();
    writeln!(transcript, "{again}\n{}", user("next", "next input")).unwrap();
    capture.poll(&shared).await;
    let phase = phase(&next).await;
    assert!(
        matches!(phase, settlement::AttemptPhase::Receipted { .. }),
        "the next input is received: {phase:?}"
    );
    pool.close().await;
    db.drop().await;
}

async fn restarted_hold(
    shared: &Arc<SharedData>,
    channel: u64,
    (nonce, message): (&str, u64),
    source: &crate::domain::human_input::native_source::Source,
) -> settlement::AttemptId {
    let mut run = b2b_context(channel, message);
    run.user_text = nonce.into();
    run.tmux_session_name = source.target["owner"].as_str().map(str::to_owned);
    run.session_key = Some("fixture-host:held".into());
    run.input_origin_ids = vec![format!("origin-{nonce}")];
    let (id, key) = r3_reserve_at(
        shared,
        channel,
        (message, nonce, Some(run.stored())),
        nonce,
        source,
        true,
        true,
    )
    .await;
    r3_keyed(shared, channel, &id, &key).await;
    id
}

async fn commit_cancel(shared: &Arc<SharedData>, channel: u64, id: &settlement::AttemptId) {
    let owner = r3_channel(shared, channel).await;
    crate::services::chat::finish::active_supply::cancel_captured(&owner, id)
        .await
        .unwrap();
}

fn held_source(
    root: &Path,
    target: serde_json::Value,
) -> crate::domain::human_input::native_source::Source {
    let transcript = root.join("runtime/held-source.jsonl");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(&transcript, "").unwrap();
    let (dev, ino) =
        crate::services::tui_o::shadow::capture::file_identity(&transcript.metadata().unwrap());
    crate::domain::human_input::native_source::Source {
        origin: crate::domain::human_input::native_source::Source::origin(
            target,
            "claude".into(),
            "native".into(),
            transcript,
        ),
        file: [dev, ino],
        offset: 0,
        binding_watermark: None,
    }
}

fn holds_input(shared: &SharedData, channel: u64) -> bool {
    crate::services::turn_orchestrator::persisted_holds_input(
        &ProviderKind::Claude,
        &shared.token_hash,
    )
    .unwrap()
    .get(&channel)
        == Some(&Some(true))
}

#[tokio::test]
async fn native_9054_answered_holds_settle_after_restart_past_a_foreign_receipt_pg() {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, discord_turn_id, record_turn_receipt};

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let channel = 9_054_501;
    let current = held_source(&root, effect_target(&root));
    let mut previous = current.clone();
    previous.target["execution_nonce"] = "previous-execution".into();
    bound_session_name(&shared, channel, &current.target.value()).await;
    let first = (chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22;
    let foreign = restarted_hold(&shared, channel, ("a-foreign", first), &previous).await;
    let keyed = restarted_hold(&shared, channel, ("b-keyed", first + 1), &previous).await;
    let committed = restarted_hold(&shared, channel, ("c-committed", first + 2), &current).await;
    commit_cancel(&shared, channel, &committed).await;
    let turns = [0, 1, 2].map(|n| discord_turn_id(channel, first + n));
    for (turn_id, provider) in turns.iter().zip(["codex", "claude", "claude"]) {
        record_turn_receipt(
            &pool,
            &TurnReceipt {
                turn_id,
                channel_id: &channel.to_string(),
                agent_id: None,
                provider,
                session_key: Some("fixture-host:answered"),
                started_at: Some("2026-12-20T03:48:00Z"),
                consumed_origin_ids: &["answered".to_owned()],
                outcome: TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now(),
            },
        )
        .await
        .unwrap();
    }
    let receipts = async || {
        sqlx::query_as::<_, (String, Vec<String>, String)>(
            "SELECT turn_id, consumed_origin_ids, terminal_outcome FROM turns ORDER BY turn_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let answered = receipts().await;
    drop(shared);
    let shared = r3_boot(&root, &authority, &pool, 2);
    let retry = async || {
        let bindings = Arc::new(
            crate::services::tui_o::writer::binding::ChannelBindingLog::new(
                channel,
                crate::services::tui_o::shadow::ShadowProvider::Claude,
            ),
        );
        crate::services::chat::finish::active_supply::port(channel, shared.clone(), bindings)
            .inner
            .retry()
            .await;
    };
    retry().await;
    let owner = r3_channel(&shared, channel).await;
    {
        let state = owner.lock().await;
        let phase = |id| &state.settlement().attempt(id).unwrap().phase;
        for id in [&keyed, &committed] {
            assert!(
                matches!(
                    phase(id),
                    settlement::AttemptPhase::Retired {
                        disposition: settlement::Disposition::Cancelled,
                        ..
                    }
                ),
                "{}: {:?}",
                id.key,
                phase(id)
            );
        }
        assert!(!matches!(
            phase(&foreign),
            settlement::AttemptPhase::Retired { .. }
        ));
    }
    assert_eq!(receipts().await, answered);
    assert!(holds_input(&shared, channel));
    sqlx::query("DELETE FROM turns WHERE provider = 'codex'")
        .execute(&pool)
        .await
        .unwrap();
    retry().await;
    assert_retired(&owner, &foreign, settlement::Disposition::Cancelled).await;
    assert!(!holds_input(&shared, channel));
    pool.close().await;
    db.drop().await;
}
