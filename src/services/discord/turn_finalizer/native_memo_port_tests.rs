use super::native_redesign_red::{r3_keyed, r3_reserve};
use super::{Fixture, SupplyCapture, b2b_active, b2b_shared, supply_rows};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
use crate::services::discord::{
    SharedData, shared_state::ChannelOwners,
    turn_completion_events::subscribe_turn_completion_events,
    turn_finalizer::native_effects::port_for_tests,
};
use crate::services::tui_input::human_frame::history::v2::{Registry, Source};
use crate::services::tui_o::{
    shadow::{SourceId, SourceRange},
    writer::{actor::native_input::NativePort, input_notices::NoticeOrigin},
};
use crate::services::turn_orchestrator::{
    native_settlement::{AttemptId, AttemptPhase, Disposition, boot::ActivationRoot},
    queued_head::v2_types::AttemptRef,
};
use adk_discord::services::discord::native_owners::ChannelOwner;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io::Write, os::unix::fs::MetadataExt, path::Path, sync::Arc};

fn activate(runtime: &Path, pool: Option<sqlx::PgPool>) -> (OwnedRuntimeRoot, Arc<SharedData>) {
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime).unwrap();
    let mut shared = b2b_shared(pool);
    let namespace = format!("claude/{}", shared.token_hash);
    let root = ActivationRoot::activate(&singleton, runtime, &namespace, || Ok(())).unwrap();
    assert!(
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .native_channel_owners
            .set(ChannelOwners::new(root).unwrap())
            .is_ok()
    );
    (singleton, shared)
}

struct Rig {
    owner: Arc<ChannelOwner>,
    fixture: Fixture,
    id: AttemptId,
    key: AttemptRef,
    capture: SupplyCapture,
    port: NativePort,
}

impl Rig {
    async fn new(root: &Path, shared: &Arc<SharedData>, channel: u64, withdraw: bool) -> Self {
        let transcript = root.join(format!("{channel}.jsonl"));
        std::fs::write(&transcript, b"").unwrap();
        let metadata = std::fs::metadata(&transcript).unwrap();
        let source = Source {
            target: json!({
                "host":"herdr_core", "root":root, "owner":"fixture-pane", "execution_nonce":"incarnation-1"
            }),
            provider: "claude".into(),
            session_id: "native".into(),
            transcript,
            file: [metadata.dev(), metadata.ino()],
            offset: 0,
            binding_watermark: None,
        };
        super::terminal::bound_session_name(shared, channel, &source.target).await;
        let (id, key) = r3_reserve(
            shared,
            channel,
            &format!("native-port-{channel}"),
            &source,
            true,
            true,
        )
        .await;
        let owners = shared.restart.native_channel_owners.get().unwrap();
        owners
            .bind_source_for_tests(channel, &id, source, 1)
            .await
            .unwrap();
        let owner = owners.channel(channel).await.unwrap();
        let ticket = owner.lock().await.native_ticket(&id).unwrap();
        let fixture = Fixture {
            history: Registry::at(root.join("frames.json")),
            ticket,
            input: Value::Null,
        };
        supply_rows(&fixture, withdraw, true);
        b2b_active(&fixture, shared).await;
        let capture = SupplyCapture::new(&fixture, &root.join(format!("capture-{channel}")), true);
        let port = port_for_tests(channel, shared.clone(), capture.bindings.clone());
        Self {
            owner,
            fixture,
            id,
            key,
            capture,
            port,
        }
    }

    async fn phase(&self) -> AttemptPhase {
        self.owner
            .lock()
            .await
            .settlement()
            .attempt(&self.id)
            .unwrap()
            .phase
            .clone()
    }

    async fn receipts(&self) -> Vec<String> {
        self.owner
            .lock()
            .await
            .native_evidence_registrations()
            .into_iter()
            .find(|registration| registration.ticket.key == self.fixture.ticket.key)
            .unwrap()
            .receipts
            .clone()
    }
}

pub(super) fn origin(fixture: &Fixture, end: u64) -> NoticeOrigin {
    let source = fixture.ticket.source.as_ref().unwrap();
    NoticeOrigin {
        record: SourceRange {
            source: SourceId {
                session_id: source.session_id.clone(),
                path: source.transcript.clone(),
                dev: source.file[0],
                ino: source.file[1],
            },
            start: 0,
            end,
        },
        logical_session: "fixture-pane".into(),
        binding_seq: 1,
        execution_nonce: "incarnation-1".into(),
    }
}

async fn poll(capture: &mut SupplyCapture, port: &NativePort) {
    capture.sources.follow(&mut capture.writer).unwrap();
    capture
        .sources
        .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
        .unwrap();
    capture.sources.tend(&mut capture.writer).unwrap();
    capture.sources.offer_native(port).await;
}

#[tokio::test(start_paused = true)]
async fn idle_native_retries_skip_the_mailbox_observation_without_custody() {
    use crate::services::tui_o::{shadow::ShadowProvider, writer::binding::ChannelBindingLog};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::ChannelId;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let (singleton, shared) = activate(&root, None);
    let channel = ChannelId::new(73369830);
    let owner = shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .channel(channel.get())
        .await
        .unwrap();
    let revision = owner.lock().await.settlement().revision();
    assert!(owner.lock().await.settlement().attempts().next().is_none());
    drop(shared.mailbox(channel));
    let mut barrier = shared.mailboxes.install_health_barrier_for_test(channel);
    await_within(shared.mailbox(channel).try_snapshot(), WAIT_CAP)
        .await
        .unwrap();
    barrier.first_answered().await;

    let bindings = ChannelBindingLog::new(channel.get(), ShadowProvider::Claude);
    let port = port_for_tests(channel.get(), shared, Arc::new(bindings));
    for _ in 0..2 {
        await_within(port.inner.retry(), WAIT_CAP).await;
    }
    assert_eq!(owner.lock().await.settlement().revision(), revision);
    drop(port);
    drop(barrier);
    drop(owner);
    drop(singleton);
}

#[tokio::test]
async fn a_cleanup_left_by_a_failed_submit_is_finished_by_the_kept_ports_retry_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().canonicalize().unwrap();
    let (_singleton, shared) = activate(&root, Some(pool.clone()));
    let channel = 83_850_022;
    let mut rig = Rig::new(&root, &shared, channel, true).await;
    r3_keyed(&shared, channel, &rig.id, &rig.key).await;
    let mut events = subscribe_turn_completion_events(&shared);

    sqlx::query(
        "ALTER TABLE message_outbox ADD CONSTRAINT reject_fixture_notice \
         CHECK (source <> 'retained_input_notice')",
    )
    .execute(&pool)
    .await
    .unwrap();
    poll(&mut rig.capture, &rig.port).await;
    let AttemptPhase::OutcomeCommitted {
        outcome,
        withdrawal_notice_acked: false,
        ..
    } = rig.phase().await
    else {
        panic!("the withdrawal must stay durably owed");
    };
    assert_eq!(outcome.disposition, Disposition::Withdrawn);
    assert!(events.try_recv().is_err());

    sqlx::query("ALTER TABLE message_outbox DROP CONSTRAINT reject_fixture_notice")
        .execute(&pool)
        .await
        .unwrap();
    poll(&mut rig.capture, &rig.port).await;
    assert!(matches!(
        rig.phase().await,
        AttemptPhase::Retired {
            disposition: Disposition::Withdrawn,
            ..
        }
    ));
    assert!(events.try_recv().unwrap().queue_is_eligible());
    poll(&mut rig.capture, &rig.port).await;
    assert!(events.try_recv().is_err());
    let notices: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM message_outbox WHERE target = $1 AND source = 'retained_input_notice'",
    )
    .bind(format!("channel:{channel}"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(notices, 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_cut_source_submits_nothing_until_a_reopened_seed_reads_new_rows_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().canonicalize().unwrap();
    let (_singleton, shared) = activate(&root, Some(pool.clone()));
    let channel = 83_850_021;
    let mut rig = Rig::new(&root, &shared, channel, false).await;
    poll(&mut rig.capture, &rig.port).await;
    assert!(rig.capture.sources.native_reductions() > 0 && rig.receipts().await.is_empty());
    r3_keyed(&shared, channel, &rig.id, &rig.key).await;

    let path = rig
        .fixture
        .ticket
        .source
        .as_ref()
        .unwrap()
        .transcript
        .clone();
    let bytes = std::fs::read(&path).unwrap();
    let kept = bytes
        .iter()
        .enumerate()
        .filter_map(|(at, byte)| (*byte == b'\n').then_some(at + 1))
        .nth(1)
        .unwrap();
    let mut file = std::fs::File::options().append(true).open(path).unwrap();
    file.set_len(kept as u64).unwrap();
    let before = rig.owner.lock().await.settlement().revision();
    let capture = &mut rig.capture;
    capture.sources.follow(&mut capture.writer).unwrap();
    let read =
        capture
            .sources
            .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed);
    assert!(read.is_err());
    capture.sources.offer_native(&rig.port).await;
    assert_eq!(rig.owner.lock().await.settlement().revision(), before);
    assert!(rig.receipts().await.is_empty());

    let user = json!({"type":"user","uuid":"again","sessionId":"native","message":{"content":"한국어 원본 입력"}});
    let end = json!({"type":"system","subtype":"turn_duration"});
    write!(file, "{user}\n{end}\n").unwrap();
    let prefix = hex::encode(Sha256::digest(&bytes[..kept]));
    let mut reopened = SupplyCapture::resume_at(
        &rig.fixture,
        &root.join("reopened-store"),
        true,
        kept as u64,
        prefix,
    );
    let port = port_for_tests(channel, shared, reopened.bindings.clone());
    poll(&mut reopened, &port).await;
    assert_eq!(rig.receipts().await, ["again"]);
    assert!(matches!(
        rig.phase().await,
        AttemptPhase::Retired {
            disposition: Disposition::Executed,
            ..
        }
    ));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn the_ports_registry_generation_holds_while_idle_and_moves_on_a_write() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let (_singleton, shared) = activate(&root, None);
    let channel = 83_850_061;
    let rig = Rig::new(&root, &shared, channel, false).await;
    let origin = origin(&rig.fixture, 0);
    let initial = rig.port.inner.snapshot(origin.clone()).await.unwrap();
    assert_eq!(initial.registrations.len(), 1);
    assert_eq!(initial.registry_revisions.len(), 1);
    let again = rig.port.inner.snapshot(origin.clone()).await.unwrap();
    assert!(Arc::ptr_eq(&initial.registrations, &again.registrations));
    let known = Some(initial.registry_revisions.as_slice());
    let work_stamp = || rig.port.inner.work_stamp();
    let first = std::task::Poll::Ready(Some(initial.registry_revisions[0]));
    assert_eq!(work_stamp(), first);
    for _ in 0..3 {
        assert!(
            rig.port
                .inner
                .snapshot_since(origin.clone(), known)
                .await
                .unwrap()
                .is_none()
        );
    }

    let other = Rig::new(&root, &shared, channel + 1, false).await;
    r3_keyed(&shared, channel + 1, &other.id, &other.key).await;
    assert_eq!(work_stamp(), first);
    assert!(
        rig.port
            .inner
            .snapshot_since(origin.clone(), known)
            .await
            .unwrap()
            .is_none()
    );

    r3_keyed(&shared, channel, &rig.id, &rig.key).await;
    let owner = shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .opened(channel)
        .unwrap();
    let lock = owner.lock().await;
    assert!(work_stamp().is_pending());
    drop(lock);
    let next = rig
        .port
        .inner
        .snapshot_since(origin, known)
        .await
        .unwrap()
        .expect("this channel has new committed evidence");
    assert_ne!(next.registry_revisions, initial.registry_revisions);
    assert_eq!(
        work_stamp(),
        std::task::Poll::Ready(Some(next.registry_revisions[0]))
    );
    assert!(!Arc::ptr_eq(&initial.registrations, &next.registrations));
    assert!(!initial.registrations[0].candidate && next.registrations[0].candidate);
    assert_eq!(next.registrations.len(), 1);
    assert_eq!(next.registrations[0].ticket, rig.fixture.ticket);
}

mod ticketless_run {
    use super::super::native_redesign_red::{r3_boot, r3_keyed, r3_reserve_at, stop_shared};
    use super::super::terminal::{bound_session_name, effect_fixture_on_transcript};
    use super::super::*;
    use super::OwnedRuntimeRoot;
    use crate::db::test_postgres_db::TestPostgresDb;
    use adk_runtime::services::transcript_view::{
        TranscriptCursor, TranscriptEventsMode, TranscriptListOptions, get_transcript_pg,
        list_transcripts_page_pg, list_transcripts_pg,
    };
    use chrono::{DateTime, SubsecRound, Utc};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    const AGENT: &str = "ticketless-agent";
    const FRAME: &str = "한국어 원본 입력";
    const JOINED: &str = "도중에 보낸 두 번째 입력";

    struct Rig {
        pool: sqlx::PgPool,
        db: TestPostgresDb,
        authority: OwnedRuntimeRoot,
        root: PathBuf,
        _runtime: crate::config::TestRuntimeRootGuard,
    }

    impl Rig {
        async fn new() -> Self {
            let runtime = crate::config::TestRuntimeRootGuard::new();
            let root = runtime.path().canonicalize().unwrap();
            let db = TestPostgresDb::create().await;
            Self {
                pool: db.connect_and_migrate().await,
                db,
                authority: adk_runtime::services::dcserver_singleton::acquire_for_tests(&root)
                    .unwrap(),
                root,
                _runtime: runtime,
            }
        }

        fn boot(&self, generation: u64) -> Arc<SharedData> {
            r3_boot(&self.root, &self.authority, &self.pool, generation)
        }

        async fn close(self) {
            self.pool.close().await;
            self.db.drop().await;
        }
    }

    struct Script {
        path: PathBuf,
        base: DateTime<Utc>,
        rows: i64,
    }

    impl Script {
        fn row(&mut self, mut row: Value) -> DateTime<Utc> {
            self.rows += 1;
            let at = self.base + chrono::Duration::seconds(self.rows);
            row["sessionId"] = json!("native");
            row["timestamp"] = json!(at.to_rfc3339());
            let file = std::fs::File::options().append(true).open(&self.path);
            writeln!(file.unwrap(), "{row}").unwrap();
            at
        }

        fn notice(&mut self, id: &str) {
            self.notify(id, "<summary>Background command completed</summary>");
        }

        fn notify(&mut self, id: &str, outcome: &str) {
            self.row(json!({
            "parentUuid":null, "isSidechain":false, "promptId":format!("prompt-{id}"), "type":"user",
            "message":{"role":"user","content":format!(
                "<task-notification>\n<task-id>{id}</task-id>\n<tool-use-id>toolu_{id}</tool-use-id>\n<status>completed</status>\n{outcome}\n</task-notification>"
            )},
            "uuid":id, "permissionMode":"auto", "origin":{"kind":"task-notification"},
            "promptSource":"system", "turnOrigin":"task_notification", "userType":"external",
            "entrypoint":"cli", "version":"2.1.355"
        }));
        }

        fn tool(&mut self, id: &str, name: &str) {
            self.row(json!({
                "type":"assistant", "uuid":id, "apiBlockIndex":0,
                "message":{"id":id, "role":"assistant", "stop_reason":"tool_use", "content":[
                    {"type":"tool_use", "id":format!("toolu_{id}"), "name":name, "input":{"command":id}}]}
            }));
            self.row(json!({
                "type":"user", "uuid":format!("{id}-result"), "message":{"role":"user", "content":[
                    {"type":"tool_result", "tool_use_id":format!("toolu_{id}"), "content":"ok"}]}
            }));
        }

        fn own(&mut self) {
            self.joined("own");
        }

        fn joined(&mut self, id: &str) {
            self.queue("enqueue", json!({"content":FRAME}));
            self.queue("dequeue", json!({}));
            self.row(json!({"type":"user", "uuid":id, "message":{"content":FRAME}}));
            self.answer(&format!("{id}-answer"), "user reply");
            self.close();
        }

        fn command(&mut self, id: &str, text: &str) {
            self.row(json!({"type":"attachment", "uuid":id, "attachment":{
                "type":"queued_command", "prompt":text, "commandMode":"prompt", "origin":{"kind":"human"}}}));
        }

        fn answer(&mut self, id: &str, text: &str) {
            self.row(json!({
                "type":"assistant", "uuid":id, "apiBlockIndex":0,
                "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":text}]}
            }));
        }

        fn close(&mut self) -> DateTime<Utc> {
            self.row(json!({"type":"system", "subtype":"turn_duration"}))
        }

        fn notified(&mut self, id: &str) -> DateTime<Utc> {
            self.notice(id);
            self.answer(&format!("{id}-answer"), &format!("{id}\0 reply"));
            self.close()
        }

        fn queue(&mut self, operation: &str, fields: Value) {
            let mut row = json!({"type":"queue-operation", "operation":operation});
            row.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            self.row(row);
        }
    }

    type Stored = (String, String, String, DateTime<Utc>, bool, String);

    async fn stored(pool: &sqlx::PgPool) -> Vec<Stored> {
        sqlx::query_as(
        "SELECT turn_id, user_message, assistant_message, created_at, channel_context, xmin::text
         FROM session_transcripts ORDER BY created_at, id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    }

    fn read(capture: &mut SupplyCapture) {
        capture.sources.follow(&mut capture.writer).unwrap();
        capture
            .sources
            .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
            .unwrap();
    }

    async fn poll_until_stored(
        capture: &mut SupplyCapture,
        shared: &Arc<SharedData>,
        pool: &sqlx::PgPool,
        turn: &str,
    ) {
        let saved = async {
            while !stored(pool).await.iter().any(|row| row.0 == turn) {
                capture.poll(shared).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let saved = tokio::time::timeout(Duration::from_secs(10), saved).await;
        assert!(saved.is_ok(), "{turn} was never stored");
    }

    async fn joined_turn(
        shared: &Arc<SharedData>,
        pool: &sqlx::PgPool,
        root: &Path,
        (channel, message): (u64, u64),
    ) -> (Fixture, Script, String) {
        let script = empty_script(root, channel);
        joined_after(shared, pool, root, (channel, message), script).await
    }

    fn empty_script(root: &Path, channel: u64) -> Script {
        let path = root.join(format!("{channel}.jsonl"));
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(&path, "").unwrap();
        Script {
            path,
            base: Utc::now().trunc_subsecs(0) - chrono::Duration::minutes(10),
            rows: 0,
        }
    }

    async fn joined_after(
        shared: &Arc<SharedData>,
        pool: &sqlx::PgPool,
        root: &Path,
        (channel, message): (u64, u64),
        script: Script,
    ) -> (Fixture, Script, String) {
        let target = json!({"host":"herdr_core", "owner":"fixture-pane", "root":root, "execution_nonce":"incarnation-1"});
        bound_session_name(shared, channel, &target).await;
        sqlx::query("INSERT INTO agents (id, name) VALUES ($1, $1) ON CONFLICT DO NOTHING")
            .bind(AGENT)
            .execute(pool)
            .await
            .unwrap();
        let key: String = sqlx::query_scalar(
            "UPDATE sessions SET agent_id = $1 WHERE channel_id = $2 RETURNING session_key",
        )
        .bind(AGENT)
        .bind(channel.to_string())
        .fetch_one(pool)
        .await
        .unwrap();
        let path = root.join(format!("{channel}.json"));
        let mut context = b2b_context(channel, message);
        context.user_text = "original".into();
        context.session_key = Some(key);
        let (fixture, _, _) = effect_fixture_on_transcript(
            shared,
            &path,
            channel,
            message,
            true,
            target,
            Some(context.stored()),
        )
        .await;
        b2b_active(&fixture, shared).await;
        let turn = crate::db::turns::discord_turn_id(channel, message);
        (fixture, script, turn)
    }

    async fn stored_by_an_older_build(
        script: &mut Script,
        pool: &sqlx::PgPool,
        channel: u64,
    ) -> String {
        script.row(json!({"type":"user", "uuid":"old", "message":{"content":"이전 입력"}}));
        script.answer("old-answer", "old reply");
        let closed = script.close();
        let turn = crate::db::turns::discord_turn_id(channel, 7);
        sqlx::query(
            "INSERT INTO session_transcripts
                 (turn_id, channel_id, user_message, assistant_message, created_at)
             VALUES ($1, $2, '이전 입력', 'old reply', $3)",
        )
        .bind(&turn)
        .bind(channel.to_string())
        .bind(closed)
        .execute(pool)
        .await
        .unwrap();
        turn
    }

    fn resume_into(capture: &SupplyCapture, path: &Path) {
        use crate::services::tui_o::writer::binding::{BindingCause, BindingRecord, BindingTarget};
        let mut events = capture.bindings.events.lock().unwrap();
        let mut event = events[0].clone();
        event.seq += 1;
        let BindingRecord::Bound {
            old, new, cause, ..
        } = &mut event.record
        else {
            panic!("the first event binds a file");
        };
        let BindingTarget::Source(left) = new.clone() else {
            panic!("the first event names its file");
        };
        let metadata = path.metadata().unwrap();
        let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&metadata);
        *new = BindingTarget::Source(crate::services::tui_o::shadow::SourceId {
            path: path.to_path_buf(),
            dev,
            ino,
            ..left.clone()
        });
        (*old, *cause) = (Some(left), BindingCause::Resume);
        let seq = event.seq;
        events.push(event);
        capture.bindings.notice.send_replace(seq);
    }

    #[tokio::test]
    async fn ticketless_runs_are_stored_once_at_their_own_time_across_a_restart_pg() {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let channel = 10_376_001;
        let (fixture, mut script, user_turn) =
            joined_turn(&shared, &pool, &dir, (channel, channel + 1)).await;
        let run = |id: &str| format!("claude-run:{channel}:{id}");

        script.own();
        let mut capture = SupplyCapture::new(&fixture, &dir.join("live-writer"), true);
        poll_until_stored(&mut capture, &shared, &pool, &user_turn).await;
        let user_row = stored(&pool).await.remove(0);
        assert_eq!(user_row.1, "original");
        assert_eq!(user_row.2, "user reply");

        let direct = script.row(json!({
            "type":"user", "uuid":"direct", "promptSource":"typed", "turnOrigin":"human",
            "message":{"role":"user", "content":"첫 번째 직접 입력"}
        }));
        let queued = |id: &str, text: &str| {
            json!({
                "type":"attachment", "uuid":id, "attachment":{
                    "type":"queued_command", "source_uuid":format!("source-{id}"),
                    "commandMode":"prompt", "origin":{"kind":"human"}, "prompt":text
                }
            })
        };
        let next = script.row(queued("next", JOINED));
        script.row(queued("interrupt", "[Request interrupted by user]"));
        script.close();
        let first = script.notified("notice-1");
        poll_until_stored(&mut capture, &shared, &pool, &run("notice-1")).await;

        let second = script.notified("notice-2");
        let mut blocked = pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE session_transcripts IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *blocked)
            .await
            .unwrap();
        for _ in 0..3 {
            tokio::time::timeout(Duration::from_secs(5), capture.poll(&shared))
                .await
                .expect("a waiting save must not hold the writer");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        blocked.rollback().await.unwrap();
        poll_until_stored(&mut capture, &shared, &pool, &run("notice-2")).await;
        let before = stored(&pool).await;

        let third = script.notified("notice-3");
        let pasted = "<task-notification>done</task-notification>\n이 알림의 원인을 분석해 줘";
        script.row(
            json!({"type":"user", "uuid":"typed", "promptSource":"typed", "turnOrigin":"human",
        "message":{"role":"user", "content":pasted}}),
        );
        read(&mut capture);
        let prefix = std::fs::read(&script.path).unwrap();
        drop(capture);
        stop_shared(shared).await;
        script.answer("typed-answer", "typed reply");
        let typed = script.close();
        script.row(
            json!({"type":"user", "uuid":"fire", "isMeta":true, "promptSource":"system",
        "turnOrigin":"scheduled", "message":{"role":"user", "content":"scheduled prompt"}}),
        );
        script.answer("fire-answer", "scheduled reply");
        let scheduled = script.close();

        let shared = rig.boot(2);
        let mut capture = SupplyCapture::resume_at(
            &fixture,
            &dir.join("restarted-writer"),
            true,
            prefix.len() as u64,
            hex::encode(Sha256::digest(&prefix)),
        );
        poll_until_stored(&mut capture, &shared, &pool, &run("fire-answer")).await;

        let rows = stored(&pool).await;
        for kept in &before {
            assert!(rows.contains(kept), "a rescan rewrote {kept:?}");
        }
        let expected = [
            ("direct", "첫 번째 직접 입력", "", direct),
            ("next", JOINED, "", next),
            ("notice-1", "", "notice-1 reply", first),
            ("notice-2", "", "notice-2 reply", second),
            ("notice-3", "", "notice-3 reply", third),
            ("typed", pasted, "typed reply", typed),
            ("fire-answer", "", "scheduled reply", scheduled),
        ]
        .map(|(id, input, reply, at)| (run(id), input.to_string(), reply.to_string(), at, false));
        let runs: Vec<_> = rows
            .iter()
            .filter(|row| row.0 != user_turn)
            .map(|(turn, input, reply, at, context, _)| {
                (turn.clone(), input.clone(), reply.clone(), *at, *context)
            })
            .collect();
        assert_eq!(runs, expected);
        assert_eq!(rows.len(), expected.len() + 1);

        let mut listed = Vec::new();
        let mut before = None;
        loop {
            let options = TranscriptListOptions {
                limit: 2,
                channel_id: None,
                q: None,
                before,
                events: TranscriptEventsMode::Full,
            };
            let page = list_transcripts_page_pg(&pool, AGENT, options)
                .await
                .unwrap();
            listed.extend(page.transcripts.into_iter().map(|row| row.turn_id));
            let Some(next) = page.next_before else { break };
            before = TranscriptCursor::decode(&next);
        }
        let newest_first: Vec<_> = rows.iter().rev().map(|row| row.0.clone()).collect();
        assert_eq!(listed, newest_first);
        rig.close().await;
    }

    #[tokio::test]
    async fn a_run_without_a_discord_input_reports_its_tokens_pg() {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let channel = 10_376_024;
        let (fixture, mut script, _) =
            joined_turn(&shared, &pool, &dir, (channel, channel + 1)).await;
        script.own();
        script.notice("notice");
        for (id, output) in [("first", 40), ("second", 2)] {
            script.row(json!({
                "type":"assistant", "uuid":id, "apiBlockIndex":0,
                "message":{"id":id, "role":"assistant", "stop_reason":"end_turn",
                    "content":[{"type":"text", "text":id}],
                    "usage":{"input_tokens":7, "cache_creation_input_tokens":11,
                        "cache_read_input_tokens":13, "output_tokens":output}}
            }));
        }
        script.close();
        let mut capture = SupplyCapture::new(&fixture, &dir.join("writer"), true);
        let turn = format!("claude-run:{channel}:notice");
        poll_until_stored(&mut capture, &shared, &pool, &turn).await;

        let mut views = list_transcripts_pg(&pool, AGENT, 10, None).await.unwrap();
        views.retain(|view| view.turn_id == turn);
        views.extend(get_transcript_pg(&pool, AGENT, &turn).await.unwrap());
        let tokens: Vec<_> = views
            .iter()
            .map(|view| {
                (
                    view.input_tokens,
                    view.cache_create_tokens,
                    view.cache_read_tokens,
                    view.output_tokens,
                )
            })
            .collect();
        assert_eq!(tokens, [(Some(7), Some(11), Some(13), Some(42)); 2]);
        rig.close().await;
    }

    #[tokio::test]
    async fn a_ticketless_run_ends_where_a_registered_input_joins_it_pg() {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let channel = 10_376_002;
        let (fixture, mut script, user_turn) =
            joined_turn(&shared, &pool, &dir, (channel, channel + 1)).await;

        script.notice("notice");
        script.answer("front", "front reply");
        script.queue("enqueue", json!({"content":FRAME}));
        script.queue(
            "remove",
            json!({"content":FRAME, "reason":"absorbed_mid_turn"}),
        );
        script.row(json!({"type":"attachment", "uuid":"own-command", "attachment":{
        "type":"queued_command", "prompt":FRAME, "commandMode":"prompt", "origin":{"kind":"human"}}}));
        script.answer("back", "back reply");
        script.close();
        let mut capture = SupplyCapture::new(&fixture, &dir.join("joined-writer"), true);
        poll_until_stored(&mut capture, &shared, &pool, &user_turn).await;
        poll_until_stored(
            &mut capture,
            &shared,
            &pool,
            &format!("claude-run:{channel}:notice"),
        )
        .await;
        let replies: Vec<_> = stored(&pool)
            .await
            .into_iter()
            .map(|row| (row.0, row.2))
            .collect();
        assert_eq!(
            replies,
            [
                (
                    format!("claude-run:{channel}:notice"),
                    "front reply".to_string()
                ),
                (user_turn, "back reply".to_string()),
            ]
        );
        rig.close().await;
    }

    #[tokio::test]
    async fn a_run_older_than_the_first_registered_input_is_never_stored_again_pg() {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let channel = 10_376_003;
        let sent = Utc::now() - chrono::Duration::minutes(8);
        let message = ((sent.timestamp_millis() - 1_420_070_400_000) as u64) << 22;
        let mut script = empty_script(&dir, channel);
        let run = |id: &str| format!("claude-run:{channel}:{id}");

        let old_turn = stored_by_an_older_build(&mut script, &pool, channel).await;
        let (fixture, mut script, user_turn) =
            joined_after(&shared, &pool, &dir, (channel, message), script).await;
        script.rows = 240;
        script.own();
        script.notified("notice");
        let mut capture = SupplyCapture::new(&fixture, &dir.join("old-writer"), true);
        poll_until_stored(&mut capture, &shared, &pool, &user_turn).await;
        poll_until_stored(&mut capture, &shared, &pool, &run("notice")).await;

        let prefix = std::fs::read(&script.path).unwrap();
        drop(capture);
        stop_shared(shared).await;
        script.notified("next");
        let shared = rig.boot(2);
        let mut capture = SupplyCapture::resume_at(
            &fixture,
            &dir.join("old-restarted-writer"),
            true,
            prefix.len() as u64,
            hex::encode(Sha256::digest(&prefix)),
        );
        poll_until_stored(&mut capture, &shared, &pool, &run("next")).await;
        let turns: Vec<_> = stored(&pool).await.into_iter().map(|row| row.0).collect();
        assert_eq!(turns, [old_turn, run("notice"), run("next"), user_turn]);
        rig.close().await;
    }

    #[tokio::test]
    async fn notice_after_synthetic_input_is_stored_pg() {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let channel = 10_376_012;
        let (fixture, mut script, _) =
            joined_turn(&shared, &pool, &dir, (channel, (1_u64 << 63) + channel)).await;
        script.own();
        script.notified("routine");
        let mut capture = SupplyCapture::new(&fixture, &dir.join("writer"), true);
        let turn = format!("claude-run:{channel}:routine");
        poll_until_stored(&mut capture, &shared, &pool, &turn).await;
        let replies: Vec<_> = stored(&pool)
            .await
            .into_iter()
            .filter(|row| row.0 == turn)
            .map(|row| row.2)
            .collect();
        assert_eq!(replies, ["routine reply"]);
        rig.close().await;
    }

    #[tokio::test]
    async fn a_synthetic_input_repeats_no_old_turn_and_loses_no_unsaved_notice_pg() {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let channel = 10_376_013;
        let run = |id: &str| format!("claude-run:{channel}:{id}");
        let mut script = empty_script(&dir, channel);
        let old_turn = stored_by_an_older_build(&mut script, &pool, channel).await;
        script.notified("unsaved");
        let synthetic = (1_u64 << 63) + channel;
        let (fixture, mut script, own_turn) =
            joined_after(&shared, &pool, &dir, (channel, synthetic), script).await;
        script.own();
        let mut capture = SupplyCapture::new(&fixture, &dir.join("synthetic-writer"), true);
        poll_until_stored(&mut capture, &shared, &pool, &own_turn).await;
        poll_until_stored(&mut capture, &shared, &pool, &run("unsaved")).await;

        let prefix = std::fs::read(&script.path).unwrap();
        drop(capture);
        stop_shared(shared).await;
        script.notified("next");
        let shared = rig.boot(2);
        let mut capture = SupplyCapture::resume_at(
            &fixture,
            &dir.join("synthetic-restarted-writer"),
            true,
            prefix.len() as u64,
            hex::encode(Sha256::digest(&prefix)),
        );
        poll_until_stored(&mut capture, &shared, &pool, &run("next")).await;
        let turns: Vec<_> = stored(&pool).await.into_iter().map(|row| row.0).collect();
        assert_eq!(turns, [old_turn, run("unsaved"), run("next"), own_turn]);
        rig.close().await;
    }

    async fn follower(
        shared: &Arc<SharedData>,
        fixture: &Fixture,
        msg: u64,
        text: &str,
        nonce: &str,
    ) -> String {
        let source = fixture.ticket.source.clone().unwrap();
        let channel = fixture.ticket.channel_id;
        let (id, key) = r3_reserve_at(
            shared,
            channel,
            (msg, text, None),
            nonce,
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
            .bind_source_for_tests(channel, &id, source, 1)
            .await
            .unwrap();
        r3_keyed(shared, channel, &id, &key).await;
        crate::db::turns::discord_turn_id(channel, msg)
    }

    #[tokio::test]
    async fn queued_unowned_answer_is_stored_but_a_join_covered_by_the_owner_is_not_duplicated_pg()
    {
        let rig = Rig::new().await;
        let shared = rig.boot(1);
        let channel = 10_376_022;
        let (fixture, mut script, owner) =
            joined_turn(&shared, &rig.pool, &rig.root, (channel, channel + 1)).await;
        let joined = follower(
            &shared,
            &fixture,
            1_585_470_000_000_000_002,
            JOINED,
            "joined",
        )
        .await;
        let frame = crate::services::tui_input::human_frame::plain_inject(
            "discord",
            "7",
            "Ada",
            "abc12345",
            "next prompt",
        );
        let next = follower(
            &shared,
            &fixture,
            1_585_470_000_000_000_003,
            &frame,
            "abc12345",
        )
        .await;
        script.queue("enqueue", json!({"content": FRAME}));
        script.queue("dequeue", json!({}));
        script.row(json!({"type":"user", "uuid":"owner", "message":{"content":FRAME}}));
        script.queue("enqueue", json!({"content":JOINED}));
        script.queue("enqueue", json!({"content":frame}));
        script.queue(
            "remove",
            json!({"content":JOINED,"reason":"absorbed_mid_turn"}),
        );
        script.command("joined", JOINED);
        script.answer("first-answer", "joined answer");
        script.close();
        let mut capture = SupplyCapture::new(&fixture, &rig.root.join("writer"), true);
        poll_until_stored(&mut capture, &shared, &rig.pool, &owner).await;
        let mut blocked = rig.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE session_transcripts IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *blocked)
            .await
            .unwrap();
        script.queue("dequeue", json!({}));
        script.row(json!({"type":"user", "uuid":"standalone", "message":{"content":frame}}));
        script.answer("second-answer", "independent answer");
        let closed = script.close();
        for _ in 0..3 {
            tokio::time::timeout(Duration::from_secs(5), capture.poll(&shared))
                .await
                .expect("a waiting save must not hold the writer");
        }
        blocked.rollback().await.unwrap();
        poll_until_stored(&mut capture, &shared, &rig.pool, &next).await;
        let rows = stored(&rig.pool).await;
        assert_eq!(rows.len(), 2);
        assert!(!rows.iter().any(|r| r.0 == joined));
        assert_eq!(
            rows.iter().find(|r| r.0 == owner).unwrap().2,
            "joined answer"
        );
        let independent = rows.iter().find(|r| r.0 == next).unwrap();
        assert_eq!(independent.3, closed);
        assert_eq!(
            (&*independent.1, &*independent.2),
            ("next prompt", "independent answer")
        );
        capture.poll(&shared).await;
        assert_eq!(stored(&rig.pool).await, rows);
        rig.close().await;
    }

    #[tokio::test]
    async fn notification_prefix_and_unowned_discord_suffix_each_have_their_own_answer_pg() {
        let rig = Rig::new().await;
        let shared = rig.boot(1);
        let channel = 10_376_023;
        let (fixture, mut script, owner) =
            joined_turn(&shared, &rig.pool, &rig.root, (channel, channel + 1)).await;
        let joined = follower(
            &shared,
            &fixture,
            1_585_470_000_000_000_004,
            JOINED,
            "join-notice",
        )
        .await;
        script.own();
        script.notice("notice");
        script.answer("front", "notification prefix");
        for n in 0..17 {
            script.row(json!({
                "type":"progress", "uuid":format!("progress-{n}"),
                "parentToolUseID":"toolu_long",
                "data":{"type":"bash_progress","fullOutput":"x".repeat(1 << 20)}
            }));
        }
        script.queue("enqueue", json!({"content":JOINED}));
        script.queue(
            "remove",
            json!({"content":JOINED,"reason":"absorbed_mid_turn"}),
        );
        script.command("incoming", JOINED);
        script.answer("back", "discord suffix");
        script.close();
        let mut capture = SupplyCapture::new(&fixture, &rig.root.join("writer"), true);
        for _ in 0..20 {
            read(&mut capture);
        }
        let notice = format!("claude-run:{channel}:notice");
        for turn in [&owner, &notice, &joined] {
            poll_until_stored(&mut capture, &shared, &rig.pool, turn).await;
        }
        let rows = stored(&rig.pool).await;
        assert_eq!(rows.len(), 3);
        let front = rows.iter().find(|r| r.0 == notice).unwrap();
        let back = rows.iter().find(|r| r.0 == joined).unwrap();
        assert_eq!((&*front.1, &*front.2), ("", "notification prefix"));
        assert_eq!((&*back.1, &*back.2), (JOINED, "discord suffix"));
        capture.poll(&shared).await;
        assert_eq!(stored(&rig.pool).await, rows);
        rig.close().await;
    }

    async fn answered_once_after_a_resume(
        first: u64,
        joined: Option<&str>,
        write: impl FnOnce(&mut Script),
    ) {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let second = first + 1;
        let (fixture, mut script, first_turn) =
            joined_turn(&shared, &pool, &dir, (first, first + 1)).await;
        if let Some(text) = joined {
            follower(&shared, &fixture, first + 2, text, "joined").await;
        }
        write(&mut script);
        let noticed = format!("claude-run:{first}:notice");
        let mut capture = SupplyCapture::new(&fixture, &dir.join("first-writer"), true);
        poll_until_stored(&mut capture, &shared, &pool, &first_turn).await;
        poll_until_stored(&mut capture, &shared, &pool, &noticed).await;
        drop(capture);

        let sent = Utc::now() - chrono::Duration::minutes(20);
        let message = ((sent.timestamp_millis() - 1_420_070_400_000) as u64) << 22;
        let (fixture, mut before, second_turn) =
            joined_turn(&shared, &pool, &dir, (second, message)).await;
        before.joined("before");
        let mut capture = SupplyCapture::new(&fixture, &dir.join("second-writer"), true);
        poll_until_stored(&mut capture, &shared, &pool, &second_turn).await;
        resume_into(&capture, &script.path);
        script.notified("after");
        let after = format!("claude-run:{second}:after");
        poll_until_stored(&mut capture, &shared, &pool, &after).await;

        let rows = stored(&pool).await;
        let answer = rows.iter().find(|row| row.0 == first_turn).unwrap();
        assert!(answer.2.ends_with("user reply"), "{}", answer.2);
        let mut turns: Vec<_> = rows.into_iter().map(|row| row.0).collect();
        let mut once = [first_turn, noticed, second_turn, after];
        turns.sort();
        once.sort();
        assert_eq!(turns, once);
        rig.close().await;
    }

    #[tokio::test]
    async fn a_channel_that_resumes_another_channels_session_repeats_no_answer_pg() {
        answered_once_after_a_resume(10_376_014, None, |script| {
            script.own();
            script.notified("notice");
        })
        .await;
    }

    #[tokio::test]
    async fn a_resumed_session_repeats_no_answer_to_a_command_queued_while_idle_pg() {
        answered_once_after_a_resume(10_376_016, None, |script| {
            script.notified("notice");
            script.queue("enqueue", json!({"content":FRAME}));
            script.queue("remove", json!({"content":FRAME}));
            script.command("own", FRAME);
            script.answer("own-answer", "user reply");
            script.close();
        })
        .await;
    }

    #[tokio::test]
    async fn a_resumed_session_repeats_no_answer_a_queued_command_joined_pg() {
        answered_once_after_a_resume(10_376_018, Some(JOINED), |script| {
            script.queue("enqueue", json!({"content":FRAME}));
            script.queue("dequeue", json!({}));
            script.row(json!({"type":"user", "uuid":"own", "message":{"content":FRAME}}));
            script.answer("front", "front reply");
            script.queue("enqueue", json!({"content":JOINED}));
            script.queue(
                "remove",
                json!({"content":JOINED, "reason":"absorbed_mid_turn"}),
            );
            script.command("joined", JOINED);
            script.answer("back", "user reply");
            script.close();
            script.notified("notice");
        })
        .await;
    }

    #[tokio::test]
    async fn a_resumed_session_repeats_no_answer_to_two_prompts_sent_together_pg() {
        answered_once_after_a_resume(10_376_020, Some(JOINED), |script| {
            script.queue("enqueue", json!({"content":FRAME}));
            script.queue("enqueue", json!({"content":JOINED}));
            script.queue("dequeue", json!({}));
            script.queue("dequeue", json!({}));
            script.row(json!({"type":"user", "uuid":"own", "message":{"content":FRAME}}));
            script.row(json!({"type":"user", "uuid":"joined", "message":{"content":JOINED}}));
            script.answer("own-answer", "user reply");
            script.close();
            script.notified("notice");
        })
        .await;
    }

    #[tokio::test]
    async fn notice_closed_before_first_receipt_is_saved_pg() {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let channel = 10_376_011;
        let (fixture, mut script, user_turn) =
            joined_turn(&shared, &pool, &dir, (channel, channel + 1)).await;
        let mut capture = SupplyCapture::new(&fixture, &dir.join("writer"), true);
        let run = |id: &str| format!("claude-run:{channel}:{id}");
        script.notified("early");
        poll_until_stored(&mut capture, &shared, &pool, &run("early")).await;
        script.own();
        script.notified("later");
        poll_until_stored(&mut capture, &shared, &pool, &user_turn).await;
        poll_until_stored(&mut capture, &shared, &pool, &run("later")).await;
        let replies: Vec<_> = stored(&pool).await.into_iter().map(|row| row.2).collect();
        assert_eq!(replies, ["early reply", "later reply", "user reply"]);
        rig.close().await;
    }

    #[tokio::test]
    async fn notice_after_large_captured_progress_survives_restart_pg() {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let channel = 10_376_012;
        let (fixture, mut script, user_turn) =
            joined_turn(&shared, &pool, &dir, (channel, channel + 1)).await;
        script.own();
        let mut capture = SupplyCapture::new(&fixture, &dir.join("writer"), true);
        poll_until_stored(&mut capture, &shared, &pool, &user_turn).await;
        script.notice("large");
        script.row(
            json!({"type":"progress", "uuid":"progress", "parentToolUseID":"toolu_large",
            "data":{"type":"bash_progress", "fullOutput":"x".repeat(33 << 19)}}),
        );
        for _ in 0..18 {
            read(&mut capture);
        }
        let prefix = std::fs::read(&script.path).unwrap();
        drop(capture);
        stop_shared(shared).await;
        script.answer("answer", "recovered reply");
        script.close();
        let shared = rig.boot(2);
        let mut capture = SupplyCapture::resume_at(
            &fixture,
            &dir.join("restarted"),
            true,
            prefix.len() as u64,
            hex::encode(Sha256::digest(&prefix)),
        );
        poll_until_stored(
            &mut capture,
            &shared,
            &pool,
            &format!("claude-run:{channel}:large"),
        )
        .await;
        let replies: Vec<_> = stored(&pool).await.into_iter().map(|row| row.2).collect();
        assert_eq!(replies, ["recovered reply", "user reply"]);
        rig.close().await;
    }

    async fn large_run_is_stored(
        channel: u64,
        input: &str,
        (progress, open_for): (&[usize], i64),
        reply: &str,
    ) {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let (fixture, mut script, _) =
            joined_turn(&shared, &pool, &dir, (channel, channel + 1)).await;
        script.own();
        script.row(json!({"type":"user", "uuid":"long", "promptSource":"typed",
            "turnOrigin":"human", "message":{"role":"user", "content":input}}));
        for (second, size) in progress.iter().enumerate() {
            script.row(json!({
                "type":"progress", "uuid":format!("progress-{second}"),
                "parentToolUseID":"toolu_long", "data":{"type":"bash_progress", "output":"",
                    "fullOutput":"x".repeat(*size), "elapsedTimeSeconds":second}
            }));
        }
        script.rows += open_for;
        script.answer("long-answer", reply);
        script.close();
        let mut capture = SupplyCapture::new(&fixture, &dir.join("long-writer"), true);
        for _ in 0..20 {
            read(&mut capture);
        }
        let turn = format!("claude-run:{channel}:long");
        poll_until_stored(&mut capture, &shared, &pool, &turn).await;
        let (stored_input, stored_reply, whole): (String, String, String) = sqlx::query_as(
            "SELECT user_message, assistant_message, events_json->0->>'content'
             FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(&turn)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(stored_input == input && stored_reply == reply);
        assert!(whole == reply, "the event keeps the whole reply");
        rig.close().await;
    }

    #[tokio::test]
    async fn an_answer_after_sixteen_mebibytes_of_progress_is_stored_pg() {
        large_run_is_stored(10_376_004, "input", (&[1 << 20; 17], 0), "reply").await;
    }

    #[tokio::test]
    async fn an_answer_after_a_row_over_the_partial_limit_is_stored_pg() {
        large_run_is_stored(10_376_006, "input", (&[33 << 19], 0), "reply").await;
    }

    #[tokio::test]
    async fn direct_input_keeps_its_last_byte_pg() {
        let input = format!("{}Z", "x".repeat(128 * 1024));
        large_run_is_stored(10_376_009, &input, (&[], 0), "ok").await;
    }

    #[tokio::test]
    async fn more_words_than_the_search_column_takes_are_stored_pg() {
        let words = |mark: &str| {
            let words: Vec<_> = (0..60_000).map(|n| format!("{mark}{n}")).collect();
            words.join(" ")
        };
        large_run_is_stored(10_376_007, &words("i"), (&[], 0), &words("r")).await;
    }

    #[tokio::test]
    async fn an_answer_thirty_days_after_its_run_opened_is_stored_pg() {
        large_run_is_stored(10_376_008, "input", (&[], 30 * 86_400), "reply").await;
    }

    #[tokio::test]
    async fn runs_that_only_call_tools_are_stored_with_their_calls_pg() {
        let rig = Rig::new().await;
        let (pool, dir) = (rig.pool.clone(), rig.root.join("runtime"));
        let shared = rig.boot(1);
        let channel = 10_376_005;
        let (fixture, mut script, _) =
            joined_turn(&shared, &pool, &dir, (channel, channel + 1)).await;
        let run = |id: &str| format!("claude-run:{channel}:{id}");
        script.own();
        script.notice("command");
        script.tool("command-call", "Bash");
        script.close();
        script.row(json!({"type":"user", "uuid":"status", "message":{"content":"/status"}}));
        script.row(json!({"type":"system", "subtype":"local_command", "parentUuid":"status"}));
        script.notify(
            "agent",
            "<summary>Agent \"review\" completed</summary>\n<result>리뷰 끝</result>\n<usage><total_tokens>5</total_tokens></usage>",
        );
        script.tool("agent-call", "Read");
        script.close();
        let mut capture = SupplyCapture::new(&fixture, &dir.join("tool-writer"), true);
        poll_until_stored(&mut capture, &shared, &pool, &run("agent")).await;
        let rows: Vec<(String, String, String, Value)> = sqlx::query_as(
            "SELECT turn_id, user_message, assistant_message, events_json
             FROM session_transcripts WHERE turn_id LIKE 'claude-run:%' ORDER BY created_at",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let calls: Vec<_> = rows
            .iter()
            .map(|(turn, input, reply, events)| {
                let tools: Vec<_> = events
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|event| event["tool_name"].as_str())
                    .collect();
                (turn.clone(), format!("{input}{reply}"), tools)
            })
            .collect();
        let expected = [("command", "Bash"), ("agent", "Read")]
            .map(|(id, tool)| (run(id), String::new(), vec![tool]));
        assert_eq!(calls, expected);
        rig.close().await;
    }
}
