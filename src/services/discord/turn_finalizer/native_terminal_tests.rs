//! Terminal rows through the writer poll: a stored interrupt barrier and a raw EOF closer.
use super::*;
use crate::services::session_host::herdr_socket_rig_tests::HerdrRig;
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::writer::{
    actor::native_input::{EvidencePort, NativePort, Snapshot, Terminal},
    input_facts::native::{
        Barrier, Projection, Registration, registrations_fingerprint,
        terminal::{RawWitness, Tail},
    },
    input_notices::NoticeOrigin,
};
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;

async fn stored_interrupt_barrier_replays(boot: bool) {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::tui_o::writer::input_facts::native::{Barrier, registrations_fingerprint};
    let mark = "[Request interrupted by user]";
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let f = Fixture::at(root.join("injected_frames.json"), 81480481, true);
    let rows = [
        serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        serde_json::json!({"type":"user","uuid":"stop","sessionId":"native","message":{"content":[{"type":"text","text":mark}]}}),
    ]
    .map(|row| format!("{row}\n"));
    std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, rows.concat()).unwrap();
    let mut shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor)).await;
    barrier_receipt(&f);
    let registrations = f.history.native_classification_registrations().unwrap();
    let (own, end) = (rows[0].len() as u64, rows.concat().len() as u64);
    let hashes = crate::services::tui_input::human_frame::history::v2::native::frame_hashes(mark);
    let stamp = registrations_fingerprint(&registrations).unwrap();
    let barrier: Barrier = serde_json::from_value(serde_json::json!({"namespace":"native-fixture","ticket":f.ticket,"membership_range":[0,own],"membership_row":"own","foreign_range":[own,end],"foreign_row":"stop","foreign_hashes":hashes,"through":end,"registrations_fingerprint":stamp})).unwrap();
    assert!(f.history.record_native_barrier(&barrier).unwrap());
    if boot {
        let inputs =
            crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(&root, 2)
                .unwrap();
        shared = b2b_shared(Some(pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        inputs.restore(&shared).await.unwrap();
    }
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("terminal-store"), true);
    capture.poll(&shared).await;
    let saved = f
        .history
        .native_settlement("native-fixture", &f.ticket)
        .unwrap();
    let outcome = saved
        .outcome
        .as_ref()
        .expect("the stored barrier is superseded");
    assert_eq!(outcome.disposition, Disposition::Cancelled);
    let proof = &outcome.extra["native_proof"];
    assert_eq!(proof["supersedes"]["interrupt_row"], "stop");
    assert!(saved.cleanup_complete);
    assert_eq!(saved.barrier("native-fixture").unwrap(), Some(barrier));
    let row = crate::services::discord::inflight::load_inflight_state_read_only(
        &ProviderKind::Claude,
        key.channel_id.get(),
    );
    assert!(row.is_none(), "the result cleans the original row once");
    let mut record = f
        .history
        .native_boot_record("native-fixture", &f.ticket)
        .unwrap();
    let validate = crate::services::discord::turn_finalizer::native_prepare::validate_saved_record;
    validate(&record).unwrap();
    record.settlement.extra["foreign_prompt_barrier"]["foreign_row"] = "other".into();
    let refused = validate(&record).unwrap_err();
    assert_eq!(refused, "native execution crosses foreign prompt barrier");
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_terminal_stored_interrupt_barrier_replays_live_and_after_boot_pg() {
    stored_interrupt_barrier_replays(false).await;
    stored_interrupt_barrier_replays(true).await;
}

#[tokio::test]
async fn native_9054_foreign_prompt_cancels_unanswered_input_live_and_after_boot_pg() {
    let meta = serde_json::json!({"type":"user","uuid":"meta","isMeta":true,"sessionId":"native","message":{"content":"<task-notification>done</task-notification>"}});
    let second = serde_json::json!({"type":"user","uuid":"foreign2","sessionId":"native","message":{"content":"두 번째 입력"}});
    let multimodal = serde_json::json!([
        {"type":"text","text":FOREIGN_PROMPT},
        {"type":"image","source":{"type":"base64","media_type":"image/png","data":"aW1hZ2U="}}
    ]);
    for (channel, foreign, before_reply) in [
        (90540100, FOREIGN_PROMPT.into(), None),
        (90540102, FOREIGN_PROMPT.into(), Some(meta)),
        (90540104, FOREIGN_PROMPT.into(), Some(second)),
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
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::queue_io::input_owner::{
        origin::{Execution, InputOrigin},
        target::{Phase, Route, route},
    };
    use crate::services::discord::turn_finalizer::native_prepare::{
        BootInputs, boot_ready, validate_saved_record,
    };
    use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};
    use serde_json::json;
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for boot in [false, true] {
        let runtime = tempfile::tempdir().expect("runtime root");
        let _runtime_root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            runtime.path(),
        );
        let root = runtime.path().join("runtime");
        let channel = channel_base + u64::from(boot);
        let f = Fixture::at(root.join("injected_frames.json"), channel, true);
        let path = &f.ticket.source.as_ref().unwrap().transcript;
        let foreign = json!({"type":"user","uuid":"foreign","sessionId":"native","message":{"content":foreign_content}});
        let assistant = json!({"type":"assistant","uuid":"reply","apiBlockIndex":0,"sessionId":"native","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"[VERIFY:9219:LOCAL4]"}],"stop_reason":"end_turn"}});
        let duration = json!({"type":"system","subtype":"turn_duration","durationMs":1000,"sessionId":"native"});
        let prompts = format!("{OWN_ROW}\n{foreign}\n");
        let own_end = OWN_ROW.len() as u64 + 1;
        let foreign_end = prompts.len() as u64;
        fs::write(path, prompts).unwrap();
        let mut shared = b2b_shared(Some(pool.clone()));
        let (key, actor) = b2b_active(&f, &shared).await;
        b2b_row(&f);
        supply_register(&f, &shared, key, Some(actor)).await;
        barrier_receipt(&f);
        let saved = || {
            f.history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
        };
        let inflight = || {
            crate::services::discord::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                channel,
            )
        };
        if boot {
            let mut before = SupplyCapture::new(&f, &root.join("before"), true);
            before.poll(&shared).await;
            let pending = saved();
            assert!(pending.barrier("native-fixture").unwrap().is_some());
            assert!(pending.outcome.is_none() && !pending.cleanup_complete);
            assert!(inflight().is_some());
            let inputs = BootInputs::prepare(&root, 2).unwrap();
            shared = b2b_shared(Some(pool.clone()));
            Arc::get_mut(&mut shared)
                .unwrap()
                .restart
                .current_generation = 2;
            inputs.restore(&shared).await.unwrap();
        }
        let mut transcript = File::options().append(true).open(path).unwrap();
        if let Some(row) = &before_reply {
            writeln!(transcript, "{row}").unwrap();
        }
        writeln!(transcript, "{assistant}\n{duration}").unwrap();
        let mut capture = SupplyCapture::new(&f, &runtime.path().join("terminal-store"), true);
        capture.poll(&shared).await;
        let settled = saved();
        let (barrier, digest) = settled.stored_barrier("native-fixture").unwrap().unwrap();
        assert_eq!(barrier.membership_row, "own");
        assert_eq!(barrier.membership_range, [0, own_end]);
        assert_eq!(barrier.foreign_row, "foreign");
        assert_eq!(barrier.foreign_range, [own_end, foreign_end]);
        if boot {
            assert_eq!(barrier.through, foreign_end);
        }
        let outcome = settled.outcome.as_ref().unwrap();
        assert_eq!(outcome.disposition, Disposition::Cancelled);
        assert_eq!(outcome.range, Some([own_end, foreign_end]));
        let proof = &outcome.extra["native_proof"];
        assert_eq!(proof["closer_range"], json!(barrier.foreign_range));
        assert_eq!(proof["supersedes"]["interrupt_row"], "foreign");
        assert_eq!(proof["supersedes"]["barrier_digest"], digest);
        assert!(settled.cleanup_complete);
        assert!(inflight().is_none());
        let mut record = f
            .history
            .native_boot_record("native-fixture", &f.ticket)
            .unwrap();
        validate_saved_record(&record).unwrap();
        record.settlement.extra["foreign_prompt_barrier"]["foreign_row"] = "other".into();
        assert_eq!(
            validate_saved_record(&record).unwrap_err(),
            "native execution crosses foreign prompt barrier"
        );
        assert!(boot_ready(&shared, key.channel_id).await);
        let mailbox = shared.mailbox(key.channel_id);
        let state = observe_claude_jsonl_turn_state(path);
        assert_eq!(state, TuiTurnState::Idle);
        let phase = if mailbox.snapshot().await.cancel_token.is_some() || state.is_busy() {
            Phase::Busy
        } else {
            Phase::Idle
        };
        assert_eq!(
            route(
                Execution::LocalTui,
                InputOrigin::HttpStart,
                "claude",
                "herdr",
                phase
            ),
            Some(Route::HerdrIdle)
        );
        control_next_head(mailbox, channel, runtime.path()).await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_terminal_raw_eof_waits_for_the_execution_end_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::at(
        runtime.path().join("runtime/injected_frames.json"),
        81480482,
        true,
    );
    let source = f.ticket.source.as_ref().unwrap();
    let own = serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}});
    let closer =
        serde_json::json!({"type":"system","subtype":"turn_duration","sessionId":"native"});
    std::fs::write(&source.transcript, format!("{own}\n{closer}")).unwrap();
    let shared = b2b_shared(Some(pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor)).await;
    barrier_receipt(&f);
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("terminal-store"), true);
    let settled = || {
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
    };
    let row = || {
        let channel = key.channel_id.get();
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            channel,
        )
    };
    capture.poll(&shared).await;
    assert_eq!(
        settled().outcome,
        None,
        "no execution end, no raw closer result"
    );
    assert!(row().is_some());
    let nonce = source.target["execution_nonce"].as_str().unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&source.transcript)
        .unwrap();
    file.write_all(b"\n").unwrap();
    capture.poll(&shared).await;
    let saved = settled();
    let outcome = saved
        .outcome
        .as_ref()
        .expect("the completed record settles");
    assert_eq!(outcome.disposition, Disposition::Executed);
    assert!(outcome.extra["native_proof"]["raw"].is_null());
    assert!(saved.cleanup_complete && row().is_none());
    let validate = crate::services::discord::turn_finalizer::native_prepare::validate_saved_record;
    for (execution, accepted) in [(nonce, true), ("another-execution", false)] {
        let mut record = f
            .history
            .native_boot_record("native-fixture", &f.ticket)
            .unwrap();
        let proof = &mut record.settlement.outcome.as_mut().unwrap().extra["native_proof"];
        let range = serde_json::from_value::<[u64; 2]>(proof["closer_range"].clone()).unwrap();
        let raw = witness(&f, range.into(), execution, String::new());
        proof["raw"] = serde_json::to_value(raw).unwrap();
        let checked = validate(&record).map_err(|e| e == "native boot result proof mismatch");
        assert_eq!(
            checked,
            if accepted { Ok(()) } else { Err(true) },
            "{execution}"
        );
    }
    pool.close().await;
    db.drop().await;
}

/// A raw closer witness for `[through, len)` of the fixture transcript.
fn witness(f: &Fixture, (through, len): (u64, u64), nonce: &str, stamp: String) -> RawWitness {
    let source = f.ticket.source.as_ref().unwrap();
    let (dev, ino, modified) = (
        source.file[0],
        source.file[1],
        std::time::SystemTime::UNIX_EPOCH,
    );
    let fingerprint = Fingerprint {
        len,
        dev,
        ino,
        modified,
        change: (0, 0),
    };
    let tail = Tail {
        through,
        prefix_hash: String::new(),
        fingerprint,
        digest: "0".repeat(64),
    };
    let (execution_nonce, registrations_fingerprint) = (nonce.into(), stamp);
    RawWitness {
        version: 1,
        tail,
        aborted: false,
        execution_nonce,
        registrations_fingerprint,
    }
}

const NONCE: &str = "incarnation-1";
const CASES: [&str; 5] = ["append", "rewrite", "rename", "digest", "stamp"];
const OWN_ROW: &str =
    r#"{"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}"#;
const FOREIGN_PROMPT: &str = "한국어 원본 입력 + LOCAL4";
const RAW_TAIL: &str =
    r#"{"type":"system","subtype":"turn_duration","sessionId":"native","probe":"A"}"#;

async fn ended_fixture(pool: &sqlx::PgPool, shared: &SharedData, rig: &HerdrRig, channel: u64) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLocation, HostedState, test_support,
    };
    use crate::services::session_host::herdr_socket_rig_tests::{
        KEY, NODE, PANE, PROVIDER, SESSION,
    };

    let channel = channel.to_string();
    let mut owner = test_support::owner(&channel);
    owner.discord_token_hash.clone_from(&shared.token_hash);
    owner.logical_key = "fixture-pane".into();
    owner.owner_node = NODE.into();
    let mut hosted = test_support::record(&owner, NONCE, HostedState::Bound);
    hosted.location = Some(HostedLocation {
        host: "herdr".into(),
        execution_node: NODE.into(),
        endpoint_config_key: KEY.into(),
        socket_addr: rig.socket().display().to_string(),
        named_session: SESSION.into(),
        pane_id: PANE.into(),
    });
    hosted.expected = Some(rig.expected(NONCE));
    sqlx::query(
        "INSERT INTO sessions
         (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution)
         VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)",
    )
    .bind(format!("claude/{}/{NODE}:fixture-{channel}", shared.token_hash))
    .bind(&shared.token_hash)
    .bind(&channel)
    .bind(serde_json::to_value(hosted).unwrap())
    .execute(pool)
    .await
    .unwrap();
    rig.show_panes(&[]);
    rig.exists(PROVIDER, false);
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
        let port = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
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
    rig: &HerdrRig,
    f: &Fixture,
    shared: &Arc<SharedData>,
    root: &Path,
) {
    let source = f.ticket.source.as_ref().unwrap();
    let path = &source.transcript;
    let rows = format!("{OWN_ROW}\n{RAW_TAIL}");
    fs::write(path, &rows).unwrap();
    let (key, actor) = b2b_active(f, shared).await;
    b2b_row(f);
    supply_register(f, shared, key, Some(actor)).await;
    barrier_receipt(f);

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
            rig.on_reply(move |call| {
                use crate::services::session_host::herdr_socket_rig_tests::HerdrRequest;
                if matches!(call.request, HerdrRequest::SessionSnapshot { .. }) {
                    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(13))
                        .unwrap();
                }
            });
            let result = capture.prove(stale).await;
            rig.on_reply(|_| {});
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

    let settled = || {
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
    };
    assert!(
        settled().outcome.is_none(),
        "{case}: refusal preserves custody"
    );
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            key.channel_id.get(),
        )
        .is_some()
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
    assert!(
        fresh
            .port
            .inner
            .offer(closed.clone(), closed, 0, fresh.origin.clone())
            .await
            .unwrap()
    );
    let saved = settled();
    let outcome = saved.outcome.unwrap();
    assert_eq!(
        outcome.disposition,
        Disposition::Executed,
        "{case}: one fresh result"
    );
    assert_eq!(
        outcome.extra["native_proof"]["raw"],
        serde_json::to_value(raw).unwrap()
    );
    assert!(saved.cleanup_complete);
}

#[tokio::test]
async fn native_8148_terminal_raw_eof_rejects_changed_file_and_reobserves_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    for (index, case) in CASES.into_iter().enumerate() {
        let channel = 81480620 + index as u64;
        let target = serde_json::json!({"host":"herdr","owner":"fixture-pane","execution_nonce":NONCE,"root":rig.socket()});
        let path = runtime
            .path()
            .join("runtime")
            .join(format!("{case}-history.json"));
        let f = Fixture::at_target(path, channel, true, target);
        let shared = b2b_shared(Some(pool.clone()));
        ended_fixture(&pool, &shared, &rig, channel).await;
        check_file_change(case, &rig, &f, &shared, runtime.path()).await;
    }
    pool.close().await;
    db.drop().await;
}

type PortReply<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Default)]
struct PollCalls {
    terminals: Vec<Terminal>,
    offers: Vec<Result<bool, String>>,
}

struct PollProbe {
    port: Arc<dyn EvidencePort>,
    append_after_proof: Mutex<Option<PathBuf>>,
    calls: Arc<Mutex<PollCalls>>,
}

impl EvidencePort for PollProbe {
    fn snapshot(&self, origin: NoticeOrigin) -> PortReply<'_, Result<Snapshot, String>> {
        self.port.snapshot(origin)
    }

    fn snapshot_since<'a>(
        &'a self,
        origin: NoticeOrigin,
        _known: Option<&'a [u64]>,
    ) -> PortReply<'a, Result<Option<Snapshot>, String>> {
        self.port.snapshot_since(origin, None)
    }

    fn offer(
        &self,
        observed: Observation,
        current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> PortReply<'_, Result<bool, String>> {
        Box::pin(async move {
            let result = self.port.offer(observed, current, index, origin).await;
            self.calls.lock().unwrap().offers.push(result.clone());
            result
        })
    }

    fn terminal(
        &self,
        observed: Observation,
        ticket: Registration,
        tail: Tail,
        origin: NoticeOrigin,
    ) -> PortReply<'_, Terminal> {
        Box::pin(async move {
            let result = self.port.terminal(observed, ticket, tail, origin).await;
            if result.is_ok()
                && let Some(path) = self.append_after_proof.lock().unwrap().take()
            {
                fs::OpenOptions::new()
                    .append(true)
                    .open(path)
                    .unwrap()
                    .write_all(b" ")
                    .unwrap();
            }
            self.calls.lock().unwrap().terminals.push(result.clone());
            result
        })
    }

    fn receipt(
        &self,
        observed: Observation,
        current: Observation,
        origin: NoticeOrigin,
    ) -> PortReply<'_, Result<(), String>> {
        self.port.receipt(observed, current, origin)
    }

    fn abstain(
        &self,
        observed: Observation,
        current: Observation,
        proofs: (Vec<Barrier>, Vec<Barrier>),
        idle: bool,
        origin: NoticeOrigin,
    ) -> PortReply<'_, Result<(), String>> {
        self.port.abstain(observed, current, proofs, idle, origin)
    }

    fn retry(&self) -> PortReply<'_, ()> {
        self.port.retry()
    }
}

fn recording_port(
    f: &Fixture,
    shared: &Arc<SharedData>,
    capture: &SupplyCapture,
    append_after_proof: Option<PathBuf>,
) -> (NativePort, Arc<Mutex<PollCalls>>) {
    let port = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
        f.ticket.channel_id,
        shared.clone(),
        capture.bindings.clone(),
    );
    let calls = Arc::new(Mutex::new(PollCalls::default()));
    let inner = Arc::new(PollProbe {
        port: port.inner,
        append_after_proof: Mutex::new(append_after_proof),
        calls: calls.clone(),
    });
    (NativePort { inner }, calls)
}

enum PollFault {
    AppendAfterProof,
    EofRead,
}

async fn check_writer_rejection(fault: PollFault) {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_terminal::read_probe::after_next_read;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let channel = 81480640;
    let target = serde_json::json!({"host":"herdr","owner":"fixture-pane","execution_nonce":NONCE,"root":rig.socket()});
    let f = Fixture::at_target(
        runtime.path().join("runtime/injected_frames.json"),
        channel,
        true,
        target,
    );
    let path = &f.ticket.source.as_ref().unwrap().transcript;
    fs::write(path, format!("{OWN_ROW}\n{RAW_TAIL}")).unwrap();
    let shared = b2b_shared(Some(pool.clone()));
    ended_fixture(&pool, &shared, &rig, channel).await;
    let (key, actor) = b2b_active(&f, &shared).await;
    b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor)).await;
    barrier_receipt(&f);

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
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("first-store"), true);
    let (port, calls) = recording_port(&f, &shared, &capture, append_path);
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
    let saved = || {
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
    };
    let row = || {
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            channel,
        )
    };
    assert!(saved().outcome.is_none() && !saved().cleanup_complete);
    assert!(row().is_some(), "the rejected poll preserves the owned row");

    let mut fresh = SupplyCapture::new(&f, &runtime.path().join("fresh-store"), true);
    let (port, calls) = recording_port(&f, &shared, &fresh, None);
    fresh.sources.offer_native(&port).await;
    let settled = saved();
    let outcome = settled
        .outcome
        .as_ref()
        .expect("a fresh poll settles the same ticket");
    assert_eq!(outcome.disposition, Disposition::Executed);
    assert!(settled.cleanup_complete && row().is_none());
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
            outcome.extra["native_proof"]["raw"],
            serde_json::to_value(calls.terminals[0].as_ref().unwrap()).unwrap()
        );
    }
    assert_eq!(saved(), settled);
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
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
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

pub(super) const EFFECT_NAMESPACE: &str = "claude/native-fixture";

pub(super) fn effect_fixture_at(path: &Path, channel: u64) -> Fixture {
    effect_fixture_for(path, channel, Some(1))
}

pub(super) fn effect_fixture_for(path: &Path, channel: u64, generation: Option<u64>) -> Fixture {
    effect_fixture_for_message(
        path,
        channel,
        channel + 1 + u64::from(generation.is_none()),
        generation,
    )
}

fn effect_fixture_for_message(
    path: &Path,
    channel: u64,
    message: u64,
    generation: Option<u64>,
) -> Fixture {
    use crate::services::tui_input::human_frame::history::v2::Registry;
    use serde_json::json;
    let mut f = Fixture::at_message(
        path.with_extension("layout"),
        channel,
        message,
        generation.is_some(),
        json!({"host":"herdr","owner":"fixture-pane","root":path.parent().unwrap(),"execution_nonce":"incarnation-1"}),
    );
    if let Some(generation) = generation {
        f.ticket.owning_episode.as_mut().unwrap().generation = generation;
    }
    f.ticket.key["identity"]["queued_generation"] = 1.into();
    f.input["identity"] = f.ticket.key["identity"].clone();
    f.history = Registry::at(path.to_path_buf());
    f.history.prepare(EFFECT_NAMESPACE, &f.input).unwrap();
    f.history
        .prepare_native(EFFECT_NAMESPACE, &f.ticket)
        .unwrap();
    f
}

pub(super) fn effect_store(
    root: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
    runtime: &Path,
    f: &Fixture,
    evidence: &crate::services::tui_o::writer::input_facts::native::Evidence,
) -> (
    crate::services::turn_orchestrator::native_settlement::ChannelStore,
    crate::services::turn_orchestrator::native_settlement::AttemptId,
) {
    use crate::services::turn_orchestrator::native_settlement as owner;
    use sha2::{Digest, Sha256};
    let ns = EFFECT_NAMESPACE;
    let id = owner::AttemptId {
        namespace: ns.into(),
        key: f.ticket.key["attempt"]["nonce"].as_str().unwrap().into(),
    };
    let mut store =
        owner::ChannelStore::open(root, runtime, ns, f.ticket.channel_id, Default::default())
            .unwrap();
    let source = f.ticket.source.as_ref().unwrap();
    let file = owner::SourceId {
        path: source.transcript.to_str().unwrap().into(),
        ino: source.file[1],
    };
    let attribution = serde_json::from_value(serde_json::json!({
        "key": &f.ticket.key, "owning_episode": &f.ticket.owning_episode,
    }))
    .unwrap();
    let primary = f.ticket.key["identity"]["primary"].as_u64().unwrap();
    let mut persist = |event| {
        let revision = store.apply(store.settlement().epoch(), event).unwrap();
        assert_eq!(store.wait_commit().unwrap(), revision);
    };
    persist(owner::SettlementEvent::Plan {
        attempt: id.clone(),
        ticket: owner::Ticket {
            input: primary,
            generation: 1,
        },
        frame: owner::Frame {
            hash: owner::FrameHash::Sha256(
                Sha256::digest(f.input["payload"]["frame"].as_str().unwrap()).into(),
            ),
            offset: 0,
        },
        attribution: Some(Box::new(attribution)),
    });
    for command in [
        owner::Command::BindSource(owner::SourceHandle {
            owner: f.ticket.channel_id,
            source: file.clone(),
            generation: 1,
            range: [0, evidence.range.1],
            ordinal: 1,
        }),
        owner::Command::MarkKeyed,
    ]
    .into_iter()
    .chain(evidence.membership_range.map(|(row, end)| {
        owner::Command::RecordReceipt(owner::Receipt {
            source: file,
            generation: 1,
            kind: owner::ReceiptKind::User,
            row,
            end,
        })
    })) {
        persist(owner::SettlementEvent::Attempt {
            attempt: id.clone(),
            command,
        });
    }
    (store, id)
}

#[test]
fn native_9054_withdrawal_notice_expiry_uses_only_discord_snowflakes() {
    use crate::services::discord::turn_finalizer::terminal_handler::withdrawal_notice_expired;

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
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::native_effects::{
        NativeEffectPorts, capture_result,
    };
    use crate::services::turn_orchestrator::native_settlement::{
        AttemptPhase, ChannelStore, EffectStep,
    };
    use serde_json::json;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    fs::create_dir_all(&root).unwrap();
    let authority =
        adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime.path()).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = b2b_shared(Some(pool.clone()));
    let without_outbox = b2b_shared(None);
    let now_ms = chrono::Utc::now().timestamp_millis();
    for (index, age_ms) in [21 * 86_400_000, 1_000].into_iter().enumerate() {
        let recent = index == 1;
        let notice_shared = if recent { &shared } else { &without_outbox };
        let message_id = ((now_ms - age_ms - 1_420_070_400_000) as u64) << 22 | 19;
        let legacy_channel = 9054400 + 2 * index as u64;
        let f = Fixture::at_message(
            root.join(format!("{legacy_channel}.json")),
            legacy_channel,
            message_id,
            false,
            json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
        );
        let cleanup = super::s2_withdraw(&f, notice_shared).await;
        for _ in 0..2 {
            assert!(
                b2b_submit(notice_shared, cleanup.clone(), &f.history)
                    .await
                    .unwrap()
            );
        }
        let done = f
            .history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap();
        assert_eq!(
            done.outcome.unwrap().disposition,
            Disposition::WithdrawnNotExecuted
        );
        assert!(done.withdrawal_notice && done.cleanup_complete);

        let channel = legacy_channel + 1;
        let f = effect_fixture_for_message(
            &root.join(format!("{channel}.json")),
            channel,
            message_id,
            Some(1),
        );
        let (key, actor) = b2b_active(&f, &shared).await;
        let row = b2b_row(&f);
        let end = supply_rows(&f, true, true);
        let evidence = serde_json::from_value(json!({
            "namespace": EFFECT_NAMESPACE, "ticket": f.ticket,
            "disposition": "withdrawn_not_executed", "range": [0, end]
        }))
        .unwrap();
        let (mut store, id) = effect_store(&authority, runtime.path(), &f, &evidence);
        let cleanup = NativeCleanup::effect_fixture(evidence, key, actor, row).unwrap();
        let (command, capture) = capture_result(store.settlement(), &id, &cleanup).unwrap();
        store
            .publish_effect(id.clone(), command, capture)
            .await
            .unwrap();
        let notice = NativeEffectPorts::new(notice_shared, Some(&cleanup));
        assert_eq!(
            notice.dispatch(&mut store, &id).await.unwrap(),
            Some(EffectStep::WithdrawalNotice)
        );
        drop(store);
        let mut store = ChannelStore::open(
            &authority,
            runtime.path(),
            EFFECT_NAMESPACE,
            channel,
            Default::default(),
        )
        .unwrap();
        assert!(matches!(
            &store.settlement().attempt(&id).unwrap().phase,
            AttemptPhase::OutcomeCommitted {
                withdrawal_notice_acked: true,
                ..
            }
        ));
        let port = NativeEffectPorts::new(&shared, Some(&cleanup));
        for step in [
            EffectStep::TerminalReceipt,
            EffectStep::Projection,
            EffectStep::ReleaseLease,
            EffectStep::QueueEligible,
        ] {
            assert_eq!(port.dispatch(&mut store, &id).await.unwrap(), Some(step));
        }
        assert_eq!(port.dispatch(&mut store, &id).await.unwrap(), None);
        assert!(store.settlement().queue_eligible(&id));
        assert!(
            crate::services::discord::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                channel,
            )
            .is_none()
        );
        for channel in [legacy_channel, channel] {
            let notices: Vec<String> = sqlx::query_scalar(
                "SELECT content FROM message_outbox WHERE target=$1 AND source='retained_input_notice'",
            )
            .bind(format!("channel:{channel}"))
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(notices.len(), usize::from(recent));
            if recent {
                assert_eq!(notices[0], "입력이 실행 전에 철회되었습니다.");
            }
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn activated_projection_resumes_after_a_crash_before_its_ack_pg() {
    use crate::services::discord::{
        inflight,
        turn_finalizer::native_effects::{NativeEffectPorts, capture_result},
    };
    use crate::services::turn_orchestrator::native_settlement::{EffectStep, boot::RevertRecovery};
    use serde_json::{Value, json};

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    fs::create_dir_all(&root).unwrap();
    let authority =
        adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime.path()).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().token_hash = "native-fixture".into();
    let channel = 9054300;
    let f = effect_fixture_at(&root.join(format!("{channel}.json")), channel);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    let evidence = super::completion::proof_in(
        &f,
        EFFECT_NAMESPACE,
        Some("original reply"),
        Disposition::Executed,
    );
    let (mut store, id) = effect_store(&authority, runtime.path(), &f, &evidence);
    let cleanup = NativeCleanup::effect_fixture(evidence, key, actor, row).unwrap();
    let (command, capture) = capture_result(store.settlement(), &id, &cleanup).unwrap();
    store
        .publish_effect(id.clone(), command, capture)
        .await
        .unwrap();
    let port = NativeEffectPorts::new(&shared, Some(&cleanup));
    assert_eq!(
        port.dispatch(&mut store, &id).await.unwrap(),
        Some(EffectStep::TerminalReceipt)
    );
    let epoch = store.settlement().epoch();
    drop(store);

    let directory = root.join("native-settlement/claude~native-fixture");
    let snapshot = directory.join(format!("{channel}.json"));
    let bytes = fs::read_to_string(&snapshot).unwrap();
    let state = bytes
        .split_once(",\"state\":")
        .unwrap()
        .1
        .strip_suffix('}')
        .unwrap();
    let lineage = uuid::Uuid::from_u128(23);
    let digest = blake3::hash(format!(r#"["{lineage}",{state}]"#).as_bytes()).to_hex();
    let marker = |payload: Value| {
        let payload = payload.to_string();
        let checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
        serde_json::to_string(&(payload, checksum)).unwrap()
    };
    fs::write(
        directory.join("activation"),
        marker(json!({"namespace": EFFECT_NAMESPACE, "lineage": lineage})),
    )
    .unwrap();
    fs::write(
        directory.join(format!("{channel}.active")),
        marker(json!({
            "namespace": EFFECT_NAMESPACE, "channel": channel, "epoch": epoch,
            "revision": 0, "digest": digest.as_str()
        })),
    )
    .unwrap();
    let before_ack = format!(
        r#"{{"format":4,"namespace":"{EFFECT_NAMESPACE}","channel":{channel},"epoch":{epoch},"digest":"{digest}","lineage":"{lineage}","state":{state}}}"#
    );
    for _ in 0..2 {
        fs::write(&snapshot, &before_ack).unwrap();
        let mut store =
            RevertRecovery::discover(Some(&authority), runtime.path(), EFFECT_NAMESPACE)
                .unwrap()
                .reopen(channel)
                .unwrap();
        assert_eq!(
            NativeEffectPorts::new(&shared, None)
                .dispatch(&mut store, &id)
                .await,
            Ok(Some(EffectStep::Projection))
        );
        assert!(inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).is_none());
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_effects_db_wait_and_late_ack_isolated_pg() {
    use crate::db::dispatched_sessions::{
        hosted_execution::{HostedExecution, HostedOwner, SourceRef},
        rotation_selector::{SelectorClear, capture_selector_pg, clear_selector_pg},
    };
    use crate::services::discord::{
        inflight,
        turn_finalizer::native_effects::{NativeEffectPorts, capture_result},
    };
    use crate::services::turn_orchestrator::{
        Intervention, InterventionMode, QueuePersistenceContext,
        native_settlement::{AttemptPhase, ChannelStore, EffectConfirmation, Refusal, StoreError},
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    fs::create_dir_all(&root).unwrap();
    let authority =
        adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime.path()).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = b2b_shared(Some(pool.clone()));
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
        Some("incarnation-1"),
    )
    .await
    .unwrap()
    .unwrap();
    let queued_id = serenity::model::id::MessageId::new(initial_channel + 10);
    let mut before = shared.turn_completion_events.subscribe();
    let mut work = Vec::new();
    for channel in initial_channel..initial_channel + 3 {
        let f = effect_fixture_at(&root.join(format!("{channel}.json")), channel);
        let (key, actor) = b2b_active(&f, &shared).await;
        let row = b2b_row(&f);
        let evidence = super::completion::proof_in(
            &f,
            EFFECT_NAMESPACE,
            Some("original reply"),
            Disposition::Executed,
        );
        let (store, id) = effect_store(&authority, runtime.path(), &f, &evidence);
        let cleanup = NativeCleanup::effect_fixture(evidence, key, actor, row).unwrap();
        work.push((key, (store, id, cleanup, channel)));
    }
    let successor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "successor".into(),
    )));
    let run = |(mut store, id, cleanup, channel): (ChannelStore, _, NativeCleanup, u64)| {
        let (shared, root, path) = (
            shared.clone(),
            authority.clone(),
            runtime.path().to_path_buf(),
        );
        tokio::spawn(async move {
            let (command, capture) = capture_result(store.settlement(), &id, &cleanup)?;
            store
                .publish_effect(id.clone(), command, capture)
                .await
                .map_err(|e| format!("{e:?}"))?;
            let old_ack = store
                .claim_effect(&id)
                .await
                .map_err(|error| format!("{error:?}"))?
                .ok_or("missing committed receipt claim")?;
            let port = NativeEffectPorts::new(&shared, Some(&cleanup));
            while port.dispatch(&mut store, &id).await?.is_some() {}
            let revision = store.settlement().revision();
            assert_eq!(
                store.ack_effect(old_ack, EffectConfirmation::Done).await,
                Err(StoreError::Refused(Refusal::EffectMismatch))
            );
            assert_eq!(store.settlement().revision(), revision);
            drop(store);
            let reopened =
                ChannelStore::open(&root, &path, EFFECT_NAMESPACE, channel, Default::default())
                    .map_err(|e| format!("{e:?}"))?;
            Ok(reopened.settlement().pending_effects().next().is_none()
                && reopened.settlement().attempt(&id).is_some_and(|attempt| {
                    matches!(attempt.phase, AttemptPhase::CleanupDone { .. })
                }))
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
        let mut next =
            inflight::load_inflight_state(&ProviderKind::Claude, initial_channel).unwrap();
        next.turn_nonce = Some("successor".into());
        next.hosted_execution_nonce = Some("successor-execution".into());
        inflight::save_inflight_state(&next).unwrap();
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
                serenity::model::id::UserId::new(7),
                serenity::model::id::MessageId::new(next.user_msg_id),
            )
            .await;
        let result = mailbox
            .enqueue(
                Intervention {
                    author_id: serenity::model::id::UserId::new(7),
                    author_is_bot: false,
                    message_id: queued_id,
                    queued_generation: crate::services::discord::runtime_store::process_generation(
                    ),
                    source_message_ids: vec![queued_id],
                    source_message_queued_generations: Vec::new(),
                    source_text_segments: Vec::new(),
                    text: "successor input remains queued".into(),
                    mode: InterventionMode::Soft,
                    created_at: std::time::Instant::now(),
                    reply_context: None,
                    has_reply_boundary: false,
                    merge_consecutive: false,
                    pending_uploads: Vec::new(),
                },
                QueuePersistenceContext::new(
                    &ProviderKind::Claude,
                    &at_latch_shared.token_hash,
                    None,
                ),
            )
            .await;
        assert!(result.enqueued && result.persistence_error.is_none());
    })
    .await;
    let row =
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, initial_channel).unwrap();
    assert_eq!(row.turn_nonce.as_deref(), Some("successor"));
    assert_eq!(row.user_msg_id, initial_channel + 1);
    assert_eq!(
        row.hosted_execution_nonce.as_deref(),
        Some("successor-execution")
    );
    let snapshot = shared
        .mailbox(ChannelId::new(initial_channel))
        .snapshot()
        .await;
    assert!(Arc::ptr_eq(
        &successor,
        snapshot.cancel_token.as_ref().unwrap()
    ));
    assert_eq!(
        snapshot
            .intervention_queue
            .iter()
            .map(|item| item.message_id)
            .collect::<Vec<_>>(),
        [queued_id]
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
        Some("successor-execution"),
    )
    .await
    .unwrap()
    .unwrap();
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
    replay_released_leases(
        &authority,
        runtime.path(),
        &pool,
        &snapshot.intervention_queue[0],
    )
    .await;
    pool.close().await;
    db.drop().await;
    isolated.unwrap();
}

async fn replay_released_leases(
    root: &crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
    runtime: &Path,
    pool: &sqlx::PgPool,
    queued: &crate::services::turn_orchestrator::Intervention,
) {
    use crate::services::discord::{
        inflight, queue_persistence_context,
        turn_finalizer::native_effects::{NativeEffectPorts, capture_result},
    };
    use crate::services::turn_orchestrator::{
        native_settlement::{ChannelStore, EffectStep},
        test_support::fail_queue_saves,
    };
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use serenity::model::id::{MessageId, UserId};
    use std::sync::atomic::Ordering;
    for (index, case) in ["persistence", "restart", "restored", "superseded"]
        .into_iter()
        .enumerate()
    {
        let channel = 9054300 + index as u64;
        let f = effect_fixture_at(&runtime.join(format!("runtime/{channel}.json")), channel);
        let shared = b2b_shared(Some(pool.clone()));
        let (key, actor) = b2b_active(&f, &shared).await;
        let row = b2b_row(&f);
        let evidence =
            super::completion::proof_in(&f, EFFECT_NAMESPACE, None, Disposition::Cancelled);
        let (mut store, id) = effect_store(root, runtime, &f, &evidence);
        let work =
            NativeCleanup::effect_fixture(evidence, key, actor.clone(), row.clone()).unwrap();
        let (command, capture) = capture_result(store.settlement(), &id, &work).unwrap();
        store
            .publish_effect(id.clone(), command, capture)
            .await
            .unwrap();
        let port = NativeEffectPorts::new(&shared, Some(&work));
        assert_eq!(
            port.dispatch(&mut store, &id).await.unwrap(),
            Some(EffectStep::TerminalReceipt)
        );
        let mailbox = shared.mailbox(key.channel_id);
        let persistence = queue_persistence_context(&shared, &ProviderKind::Claude, key.channel_id);
        let superseded = case == "superseded";
        let watch = if superseded {
            assert_eq!(
                inflight::clear_inflight_state_for_snapshot(&ProviderKind::Claude, &row),
                inflight::GuardedClearOutcome::Cleared
            );
            let mut next = row.clone();
            next.turn_nonce = Some("next-turn".into());
            next.hosted_execution_nonce = Some("next-execution".into());
            next.request_owner_user_id = 8;
            next.session_key = Some("next-session".into());
            next.user_msg_id += 1;
            next.current_msg_id = next.user_msg_id;
            next.finalizer_turn_id = next.user_msg_id;
            next.save_generation = 0;
            inflight::save_inflight_state_create_new(&next).unwrap();
            let fresh =
                inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).unwrap();
            assert_eq!(fresh.save_generation, 1);
            mailbox
                .restore_active_turn(
                    Arc::new(CancelToken::from_persisted_turn_nonce(next.turn_nonce)),
                    UserId::new(8),
                    MessageId::new(next.user_msg_id),
                )
                .await;
            None
        } else {
            Some(
                inflight::row_removed::watch(&ProviderKind::Claude, channel)
                    .unwrap()
                    .unwrap(),
            )
        };
        assert_eq!(
            port.dispatch(&mut store, &id).await.unwrap(),
            Some(EffectStep::Projection)
        );
        if let Some(watch) = watch {
            await_within(watch.removed(), WAIT_CAP).await;
        }
        assert_eq!(
            store.claim_effect(&id).await.unwrap().unwrap().superseded(),
            superseded
        );
        let mut replay = b2b_shared(Some(pool.clone()));
        let resume = match case {
            "persistence" => {
                assert!(mailbox.enqueue(queued.clone(), persistence).await.enqueued);
                fail_queue_saves(key.channel_id, 1);
                assert_eq!(
                    port.dispatch(&mut store, &id).await.unwrap_err(),
                    "native lease release persistence unconfirmed"
                );
                assert!(actor.is_completion_cleanup());
                assert_eq!(mailbox.snapshot().await.intervention_queue.len(), 1);
                port
            }
            "superseded" => {
                let ended = mailbox
                    .finish_turn(persistence)
                    .await
                    .removed_token
                    .unwrap();
                assert_eq!(ended.turn_nonce(), Some("next-turn"));
                assert!(mailbox.snapshot().await.cancel_token.is_none());
                NativeEffectPorts::new(&shared, None)
            }
            _ => {
                drop(store);
                store = ChannelStore::open(
                    root,
                    runtime,
                    EFFECT_NAMESPACE,
                    channel,
                    Default::default(),
                )
                .unwrap();
                for generation in [0, 1] {
                    Arc::get_mut(&mut replay)
                        .unwrap()
                        .restart
                        .current_generation = generation;
                    assert!(
                        NativeEffectPorts::new(&replay, None)
                            .dispatch(&mut store, &id)
                            .await
                            .is_err()
                    );
                }
                Arc::get_mut(&mut replay)
                    .unwrap()
                    .restart
                    .current_generation = 2;
                if case == "restored" {
                    b2b_active(&f, &replay).await;
                }
                NativeEffectPorts::new(&replay, None)
            }
        };
        assert_eq!(
            resume.dispatch(&mut store, &id).await.unwrap(),
            Some(EffectStep::ReleaseLease)
        );
        let expected = (!superseded).then_some(EffectStep::QueueEligible);
        assert_eq!(resume.dispatch(&mut store, &id).await.unwrap(), expected);
        assert_eq!(resume.dispatch(&mut store, &id).await.unwrap(), None);
        assert_eq!(store.settlement().queue_eligible(&id), !superseded);
        if superseded {
            assert_eq!(
                inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel)
                    .unwrap()
                    .turn_nonce
                    .as_deref(),
                Some("next-turn")
            );
        } else if case == "persistence" {
            assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 0);
        } else {
            assert!(
                replay
                    .mailbox(key.channel_id)
                    .snapshot()
                    .await
                    .cancel_token
                    .is_none()
            );
            assert_eq!(replay.restart.global_active.load(Ordering::SeqCst), 0);
        }
    }
}
