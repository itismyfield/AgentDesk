use super::*;
use crate::services::session_host::{
    HostKind,
    herdr_socket_rig_tests::{HerdrRig, PROVIDER},
    registry::session_core_rig_tests::FakeCore,
};
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::writer::{
    actor::native_input::{EvidencePort, NativePort, ReceiptReply, Snapshot, Terminal},
    input_facts::native::{
        Barrier, Evidence, Projection, Registration, registrations_fingerprint,
        terminal::{RawWitness, Tail},
    },
    input_notices::NoticeOrigin,
};
use crate::services::turn_orchestrator::native_settlement as settlement;
use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;

async fn stored_interrupt_barrier_replays(boot: bool) {
    use super::native_redesign_red::r3_boot;
    let mark = "[Request interrupted by user]";
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = r3_boot(&root, &authority, &pool, 1);
    let mut run = b2b_context(81480481, 81480482);
    run.session_key = Some("fixture-host:interrupt".into());
    let (f, id, mut owner) = effect_fixture_with_context(
        &shared,
        &root.join("runtime/interrupt.json"),
        run.channel_id,
        run.user_msg_id,
        true,
        effect_target(&root),
        Some(run.stored()),
    )
    .await;
    let rows = [
        serde_json::json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        serde_json::json!({"type":"user","uuid":"stop","sessionId":"native","message":{"content":[{"type":"text","text":mark}]}}),
    ].map(|row| format!("{row}\n"));
    std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, rows.concat()).unwrap();
    b2b_active(&f, &shared).await;
    use crate::services::discord::admin_host_guard::tests as api;
    run.turn_nonce = Some(f.ticket.owning_episode.as_ref().unwrap().turn_nonce.clone());
    let key = api::start_writer_session(&shared, &run).await;
    let (own, end) = (rows[0].len() as u64, rows.concat().len() as u64);
    exact_member(&owner, &id, &f, own, end).await;
    let hashes = crate::services::tui_input::human_frame::history::v2::native::frame_hashes(mark);
    let stamp =
        registrations_fingerprint(&owner.lock().await.native_evidence_registrations()).unwrap();
    let observed: Barrier = serde_json::from_value(serde_json::json!({
        "namespace":id.namespace,"ticket":f.ticket,"membership_range":[0,own],
        "membership_row":"own","foreign_range":[own,end],"foreign_row":"stop",
        "foreign_hashes":hashes,"through":end,"registrations_fingerprint":stamp
    }))
    .unwrap();
    let typed = settlement::Barrier::foreign(observed).unwrap();
    owner
        .lock()
        .await
        .commit_observed_barrier(&id, &f.ticket, typed.clone())
        .await
        .unwrap();
    if boot {
        drop(owner);
        drop(shared);
        shared = r3_boot(&root, &authority, &pool, 2);
        owner = effect_owner(&shared, f.ticket.channel_id).await;
    }
    assert_eq!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&id)
            .unwrap()
            .phase
            .barrier(),
        Some(&typed)
    );
    let mut capture = SupplyCapture::new(&f, &root.join("terminal-store"), true);
    let (bad, bad_calls) = recording_port(&f, &shared, &capture, None, true);
    capture.sources.offer_native(&bad).await;
    assert!(bad_calls.lock().unwrap().offers[0].is_err());
    assert_eq!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&id)
            .unwrap()
            .phase
            .barrier(),
        Some(&typed),
    );
    let mut retry = SupplyCapture::new(&f, &root.join("terminal-reobserve"), true);
    let (port, calls) = recording_port(&f, &shared, &retry, None, false);
    retry.sources.offer_native(&port).await;
    assert_eq!(calls.lock().unwrap().offers, [Ok(true)]);
    assert_eq!(
        serde_json::to_value(&calls.lock().unwrap().proofs[0]).unwrap()["supersedes"]["interrupt_row"],
        "stop",
    );
    assert_retired(&owner, &id, settlement::Disposition::Cancelled).await;
    api::assert_writer_idle(&pool, &key).await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_terminal_stored_interrupt_barrier_replays_live_and_after_boot_pg() {
    if !crate::services::discord::admin_host_guard::tests::api_child(concat!(
        module_path!(),
        "::native_8148_terminal_stored_interrupt_barrier_replays_live_and_after_boot_pg"
    )) {
        return;
    }
    stored_interrupt_barrier_replays(false).await;
    stored_interrupt_barrier_replays(true).await;
}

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
    use super::native_redesign_red::{r3_boot, stop_shared};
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
    use super::native_redesign_red::r3_boot;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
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
    let port = crate::services::discord::turn_finalizer::native_effects::port_for_tests(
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

const NONCE: &str = "incarnation-1";
const CASES: [&str; 5] = ["append", "rewrite", "rename", "digest", "stamp"];
const OWN_ROW: &str =
    r#"{"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}"#;
const RAW_TAIL: &str =
    r#"{"type":"system","subtype":"turn_duration","sessionId":"native","probe":"A"}"#;

pub(super) async fn bound_herdr_session(
    shared: &SharedData,
    channel: u64,
    target: &serde_json::Value,
) {
    use crate::db::dispatched_sessions::hosted_execution::test_support;

    if let Some(pool) = shared.pg_pool.as_ref() {
        let provider = shared.provider.as_str();
        test_support::insert_herdr_target(pool, provider, &shared.token_hash, channel, target)
            .await;
    }
}

pub(super) async fn ended_fixture(
    pool: &sqlx::PgPool,
    shared: &SharedData,
    rig: &HerdrRig,
    channel: u64,
    nonce: &str,
) {
    let _ = running_fixture(pool, shared, rig, channel, nonce, None).await;
    rig.exists(PROVIDER, false);
}

async fn running_fixture(
    pool: &sqlx::PgPool,
    shared: &SharedData,
    rig: &HerdrRig,
    channel: u64,
    nonce: &str,
    core: Option<&FakeCore>,
) -> (
    serde_json::Value,
    Option<crate::config::session_hosts::ForcedSessionHosts>,
) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLocation, HostedState, test_support,
    };
    use crate::services::session_host::herdr_socket_rig_tests::{KEY, NODE, PANE, SESSION};

    let channel = channel.to_string();
    let mut owner = test_support::owner(&channel);
    owner.discord_token_hash.clone_from(&shared.token_hash);
    owner.logical_key = "fixture-pane".into();
    owner.owner_node = NODE.into();
    owner.provider = shared.provider.as_str().into();
    let mut hosted = test_support::record(&owner, nonce, HostedState::Bound);
    hosted.location = Some(HostedLocation {
        host: "herdr".into(),
        execution_node: NODE.into(),
        endpoint_config_key: KEY.into(),
        socket_addr: rig.socket().display().to_string(),
        named_session: SESSION.into(),
        pane_id: PANE.into(),
    });
    let mut expected = rig.expected(nonce);
    expected.binding_provider.clone_from(&owner.provider);
    hosted.expected = Some(expected);
    let hosts = core.map(|core| core.take_over(&mut hosted, &[]));
    test_support::insert_session(pool, &hosted).await;
    rig.show_panes(&[]);
    rig.exists(PROVIDER, true);
    let at = hosted.location.unwrap();
    let target = serde_json::json!({
        "host": at.host, "owner": owner.logical_key,
        "root": at.socket_addr, "execution_nonce": nonce,
    });
    (target, hosts)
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
        let port = crate::services::discord::turn_finalizer::native_effects::port_for_tests(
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
    rig: &HerdrRig,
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
    use super::native_redesign_red::r3_boot;
    use crate::db::test_postgres_db::TestPostgresDb;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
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
    use crate::services::discord::turn_finalizer::active_supply::canonical_host;
    match canonical_host(shared, pool, ChannelId::new(channel)).await {
        HostedLookup::Found(row) => row,
        other => panic!("{other:?}"),
    }
}

pub(super) fn serve_writer(
    channel: u64,
    shared: &Arc<SharedData>,
    provider: ShadowProvider,
    writer: SupplyWriter,
    bindings: Arc<SupplyBindings>,
) -> impl AsyncFnOnce() + use<> {
    use crate::services::tui_o::{
        turn_mode::TestConfirmation,
        writer::{
            WriterConfig,
            actor::{Owing, native_input::spawn_native},
            host::{OwedView, process_readiness},
        },
    };
    use tokio::sync::watch;
    let turns = TestConfirmation::new(channel);
    let readiness = process_readiness();
    let claim = readiness.claim_for_test(channel);
    let owing = Owing::default();
    readiness.track_owed_for_test(
        channel,
        OwedView {
            published: owing.published.subscribe(),
            demand: owing.demand.clone(),
        },
    );
    let (stop, stopped) = watch::channel(false);
    let port = crate::services::discord::turn_finalizer::native_effects::port_for_tests(
        channel,
        shared.clone(),
        bindings.clone(),
    );
    let actor = spawn_native(
        &WriterConfig {
            enabled: true,
            ..Default::default()
        },
        None,
        writer,
        provider,
        bindings,
        (
            stopped,
            watch::channel(false).0,
            watch::channel(None).0,
            owing,
        ),
        Some(port),
    )
    .unwrap();
    async move || {
        stop.send_replace(true);
        actor.await.unwrap();
        drop((claim, turns));
    }
}

async fn exit_notices(pool: &sqlx::PgPool, channel: u64) -> Vec<String> {
    sqlx::query_scalar("SELECT content FROM message_outbox WHERE target=$1 ORDER BY id")
        .bind(format!("channel:{channel}"))
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn claude_exit_mid_turn(row: RowAtNotice, core: Option<&FakeCore>) {
    use super::native_redesign_red::{r3_boot, r3_channel, r3_keyed, r3_reserve, stop_shared};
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
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let channel = 94830001;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let (target, _hosts) = running_fixture(&pool, &shared, &rig, channel, &nonce, core).await;

    let transcript = dir.join("mid-turn.jsonl");
    let answer = json!({"type":"assistant","uuid":"answer","sessionId":"native","apiBlockIndex":0,
        "message":{"id":"answer","role":"assistant",
            "content":[{"type":"text","text":"output before the exit"}]}});
    fs::write(&transcript, format!("{OWN_ROW}\n")).unwrap();
    let meta = fs::metadata(&transcript).unwrap();
    let source = crate::domain::human_input::native_source::Source {
        target,
        provider: "claude".into(),
        session_id: "native".into(),
        file: [meta.dev(), meta.ino()],
        transcript,
        offset: 0,
        binding_watermark: None,
    };
    let (id, key) = r3_reserve(&shared, channel, "mid-turn", &source, true, true).await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source_for_tests(channel, &id, source, 1)
        .await
        .unwrap();
    let mut owner = r3_channel(&shared, channel).await;
    let ticket = owner.lock().await.native_ticket(&id).unwrap();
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
    write!(file, "{answer}\n{{\"type\":\"").unwrap();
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
        rig.exists(PROVIDER, false);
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
        use crate::services::{herdr_launch::retire::Scope, session_host::registry::retire};
        let ended = hosted_row(&shared, &pool, channel).await;
        retire(&pool, &ended, Scope::Missing).await.unwrap();
    }
    if row == RowAtNotice::Replaced {
        install_next_execution(&shared, &pool, channel).await;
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
        crate::services::discord::turn_finalizer::native_effects::port_for_tests(
            channel,
            shared.clone(),
            bindings,
        )
        .inner
        .retry()
        .await;
    }
    let notices = notices().await;
    let log = fs::read_to_string(log.path()).unwrap();
    let active = shared.mailbox(turn.channel_id).has_active_turn().await;
    assert_eq!(active, Ok(false), "the exited provider's turn is released");
    if row == RowAtNotice::NoRestart {
        use super::native_redesign_red::{r3_context, r3_reserve_at};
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
        .filter(|line| line.contains("herdr_provider_exit"))
        .collect();
    assert_eq!(exits.len(), 1, "{log}");
    let status = exits[0].contains("exit_code=37");
    assert_eq!(status, row != RowAtNotice::PaneClosed, "{}", exits[0]);
    if !row_ended_first {
        for field in [
            if core.is_some() {
                "herdr_event=\"session_ended\""
            } else {
                "herdr_event=\"pane_missing\""
            },
            "provider_pid=",
            "provider_start=",
        ] {
            assert!(exits[0].contains(field), "{field}: {}", exits[0]);
        }
    }
    assert_eq!(posts, ["output before the exit"]);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("공급자 프로세스가 종료되어"));
    for recovery in ["재시작", "restart", "끝까지 전달하지 못했습니다"] {
        assert!(!notices[0].contains(recovery), "{}", notices[0]);
    }
}

fn exit_provider(provider: &str, nonce: &str, cwd: &Path, rig: &HerdrRig, core: Option<&FakeCore>) {
    let context =
        crate::services::tui_prompt_dedupe::binding_context::context_path(provider, nonce).unwrap();
    fs::create_dir_all(context.parent().unwrap()).unwrap();
    let launch = crate::services::herdr_launch::HerdrLaunchCommand {
        cwd: cwd.to_path_buf(),
        command: "bash -c 'exit 37'".into(),
    }
    .with_exit_status(&context);
    let status = std::process::Command::new("bash")
        .arg("-c")
        .arg(launch.command)
        .current_dir(launch.cwd)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(37));
    match core {
        Some(core) => core.world().sessions[0].end(status.code()),
        None => rig.exists(PROVIDER, false),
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

async fn released_by_its_writer(shared: &Arc<SharedData>, channel: ChannelId) {
    poll_within(
        async || match shared.mailbox(channel).has_active_turn().await {
            Ok(false) => Ok(()),
            active => Err(format!("active turn: {active:?}")),
        },
        WAIT_CAP,
        "the exited provider's turn ends without the periodic recovery pass",
    )
    .await
    .unwrap();
}

struct NextCodexLaunch(Option<crate::domain::host_observation::EffortResume>);

impl crate::services::codex::herdr_turn::CodexHerdrPorts for NextCodexLaunch {
    fn launch_host(&self) -> Option<Arc<dyn crate::services::herdr_launch::HerdrLaunchHost>> {
        None
    }

    fn attach(
        &self,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: &crate::services::tui_prompt_dedupe::binding_events::SourceId,
        _: crate::services::claude::herdr_turn::Confirmed<'_>,
    ) -> Result<bool, String> {
        Err("no attach".into())
    }

    fn confirm_bound(
        &self,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: crate::services::claude::herdr_turn::Confirmed<'_>,
    ) -> Result<(), String> {
        Err("no bound".into())
    }

    fn owner_port(&self) -> crate::services::herdr_launch::OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }

    fn effort_resume(
        &self,
    ) -> Result<Option<crate::domain::host_observation::EffortResume>, String> {
        Ok(self.0.clone())
    }
}

pub(super) struct BindingLogRoot(Option<PathBuf>);

impl BindingLogRoot {
    pub(super) fn enter(root: &Path) -> Self {
        use crate::services::tui_prompt_dedupe::binding_events;
        let previous = Self(binding_events::test_root());
        binding_events::set_test_root(Some(root));
        previous
    }
}

impl Drop for BindingLogRoot {
    fn drop(&mut self) {
        crate::services::tui_prompt_dedupe::binding_events::set_test_root(self.0.as_deref());
    }
}

fn started_codex(root: &Path, channel: u64) -> (String, String, PathBuf) {
    use crate::services::tui_prompt_dedupe::{
        self as dedupe,
        binding_context::{CapturedContext, HookBindingEnvelope, PreparedIncarnation},
        binding_events::HookSignal,
    };
    let native = uuid::Uuid::new_v4().to_string();
    let sessions = root.join("codex/sessions");
    let day = sessions.join("2026/12/25");
    fs::create_dir_all(&day).unwrap();
    let rollout = day.join(format!("rollout-{native}.jsonl"));
    let now = chrono::Utc::now();
    let meta = serde_json::json!({"type":"session_meta","timestamp":now,"payload":{
        "id":native,"timestamp":now,"source":"cli","cwd":"/tmp","originator":"codex_cli_rs"}});
    fs::write(&rollout, format!("{meta}\n")).unwrap();
    let logical = "fixture-pane";
    let prepared = PreparedIncarnation::prepare_at(
        "codex",
        logical,
        Some(channel),
        None,
        false,
        Some(sessions),
    )
    .unwrap();
    crate::services::tmux_common::spawn_markers::stamp_spawn_markers(logical, Some(&prepared))
        .unwrap();
    let nonce = prepared.context.execution_nonce.clone();
    dedupe::install_herdr_execution(logical, &nonce);
    dedupe::register_codex_herdr_placeholder(logical, channel);
    let hook = HookSignal {
        event: "session_start".into(),
        source: Some("startup".into()),
        transcript_path: Some(rollout.display().to_string()),
        received_at: now,
        published_at: None,
    };
    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(prepared.context.into()),
        observed: Default::default(),
    };
    assert!(dedupe::observe_codex_herdr_hook(&native, &hook, Some(&envelope)).is_some());
    dedupe::release_herdr_execution(logical, &nonce);
    let _ = dedupe::clear_tmux_runtime_binding(logical);
    (nonce, native, rollout)
}

#[tokio::test]
async fn a_codex_exit_mid_turn_resumes_its_thread_for_the_next_message_pg() {
    codex_exit_mid_turn(true, None).await;
    for kind in [HostKind::Rex, HostKind::HerdrCore] {
        codex_exit_mid_turn(true, Some(&FakeCore::start(kind))).await;
    }
}

#[tokio::test]
async fn a_codex_pane_closed_mid_turn_resumes_its_thread_for_the_next_message_pg() {
    codex_exit_mid_turn(false, None).await;
}

async fn codex_exit_mid_turn(status_written: bool, core: Option<&FakeCore>) {
    use super::native_redesign_red::{r3_channel, r3_keyed, r3_reserve_at};
    use crate::db::dispatched_sessions::hosted_execution::HostedLookup;
    use crate::services::codex::herdr_turn::{CodexHerdrTurn, launch_of_for_test};
    use crate::services::discord::{
        commands::effort_restart::intent::herdr_resume,
        turn_finalizer::{active_supply::canonical_host, native_prepare::fixtures::activate},
    };
    use serde_json::json;
    use std::os::unix::fs::MetadataExt;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let _log = BindingLogRoot::enter(&root);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
    shared.settings.write().await.provider = ProviderKind::Codex;
    activate(&shared, &root);
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let channel = 94830002;
    let (nonce, native, rollout) = started_codex(&root, channel);
    let (target, _hosts) = running_fixture(&pool, &shared, &rig, channel, &nonce, core).await;

    let meta = fs::metadata(&rollout).unwrap();
    let source = crate::domain::human_input::native_source::Source {
        target,
        provider: "codex".into(),
        session_id: native.clone(),
        file: [meta.dev(), meta.ino()],
        transcript: rollout.clone(),
        offset: meta.len(),
        binding_watermark: None,
    };
    let mut run = b2b_context(channel, channel + 1);
    run.provider = ProviderKind::Codex;
    if core.is_some() {
        run.logical_channel_id = Some(channel + 3);
        run.thread_id = Some(channel);
    }
    let input = (run.user_msg_id, run.user_text.as_str(), Some(run.stored()));
    let (id, key) = r3_reserve_at(&shared, channel, input, "mid-turn", &source, true, true).await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source_for_tests(channel, &id, source, 1)
        .await
        .unwrap();
    let owner = r3_channel(&shared, channel).await;
    let ticket = owner.lock().await.native_ticket(&id).unwrap();
    let f = Fixture {
        history: crate::services::tui_input::human_frame::history::v2::Registry::at(
            root.join("runtime/frames.json"),
        ),
        ticket,
        input: serde_json::Value::Null,
    };
    let (turn, _) = b2b_active(&f, &shared).await;
    r3_keyed(&shared, channel, &id, &key).await;
    let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
    for row in [
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"one"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
            "internal_chat_message_metadata_passthrough":{"turn_id":"one"},
            "content":[{"type":"input_text","text":"한국어 원본 입력"}]}}),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    let mut capture = SupplyCapture::new(&f, &root, true);
    capture.poll(&shared).await;
    let finish_writer = serve_writer(
        channel,
        &shared,
        ShadowProvider::Codex,
        capture.writer,
        capture.bindings,
    );

    if status_written {
        exit_provider("codex", &nonce, &root, &rig, core);
    } else {
        rig.exists(PROVIDER, false);
    }
    released_by_its_writer(&shared, turn.channel_id).await;
    finish_writer().await;

    let HostedLookup::Found(row) = canonical_host(&shared, &pool, turn.channel_id).await else {
        panic!("canonical row");
    };
    let crate::db::dispatched_sessions::hosted_execution::HostedRecord::Known(record) = &row.record
    else {
        panic!("retired execution");
    };
    let notices = exit_notices(&pool, channel).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("공급자 프로세스가 종료되어"));
    let next = NextCodexLaunch(herdr_resume(&shared, turn.channel_id).await.unwrap());
    let at = record.location.as_ref().unwrap();
    let launch = launch_of_for_test(
        &CodexHerdrTurn {
            session_id: None,
            pool: &pool,
            owner: record.owner.clone(),
            channel_id: channel,
            endpoint: crate::services::herdr_launch::HerdrLaunchEndpoint {
                execution_node: at.execution_node.clone(),
                config_key: at.endpoint_config_key.clone(),
                socket_addr: at.socket_addr.clone(),
                herdr_session: at.named_session.clone(),
            },
            row: Some(&row.record),
            prompt: "next message",
            working_dir: "/tmp",
            system_prompt: None,
            allowed_tools: &[],
            model: None,
            effort: None,
            fast_mode: None,
            compact_token_limit: None,
            cancel: None,
            bootstrap: false,
        },
        Some(&root.join("codex")),
        &next,
        crate::services::discord::HERDR_OWNER_PORT,
    );
    let launch = launch.map(|launch| (launch.resume, launch.expected_native_session_id));
    pool.close().await;
    db.drop().await;
    assert_eq!(launch, Ok((true, Some(native))));
}

type PortReply<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Default)]
struct PollCalls {
    terminals: Vec<Terminal>,
    offers: Vec<Result<bool, String>>,
    proofs: Vec<Evidence>,
    receipts: Vec<Result<ReceiptReply, String>>,
}

struct PollProbe {
    port: Arc<dyn EvidencePort>,
    append_after_proof: Mutex<Option<PathBuf>>,
    change_interrupt: bool,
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
        mut observed: Observation,
        mut current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> PortReply<'_, Result<bool, String>> {
        Box::pin(async move {
            if self.change_interrupt {
                let mut bad = serde_json::to_value(&observed.evidence[index]).unwrap();
                bad["supersedes"]["interrupt_row"] = "other".into();
                let bad: Evidence = serde_json::from_value(bad).unwrap();
                observed.evidence[index] = bad.clone();
                current.evidence[index] = bad;
            }
            let proof = observed.evidence[index].clone();
            let result = self.port.offer(observed, current, index, origin).await;
            let mut calls = self.calls.lock().unwrap();
            calls.offers.push(result.clone());
            calls.proofs.push(proof);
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
    ) -> PortReply<'_, Result<ReceiptReply, String>> {
        Box::pin(async move {
            let result = self.port.receipt(observed, current, origin).await;
            self.calls.lock().unwrap().receipts.push(result.clone());
            result
        })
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
    change_interrupt: bool,
) -> (NativePort, Arc<Mutex<PollCalls>>) {
    let port = crate::services::discord::turn_finalizer::native_effects::port_for_tests(
        f.ticket.channel_id,
        shared.clone(),
        capture.bindings.clone(),
    );
    let calls = Arc::new(Mutex::new(PollCalls::default()));
    let inner = Arc::new(PollProbe {
        port: port.inner,
        append_after_proof: Mutex::new(append_after_proof),
        change_interrupt,
        calls: calls.clone(),
    });
    (NativePort { inner }, calls)
}

enum PollFault {
    AppendAfterProof,
    EofRead,
}

async fn check_writer_rejection(fault: PollFault) {
    use super::native_redesign_red::r3_boot;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_terminal::read_probe::after_next_read;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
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
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("first-store"), true);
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

pub(super) type EffectOwner = Arc<adk_discord::services::discord::native_owners::ChannelOwner>;

pub(super) async fn effect_fixture(
    shared: &Arc<SharedData>,
    path: &Path,
    channel: u64,
    primary: bool,
    target: serde_json::Value,
) -> (Fixture, settlement::AttemptId, EffectOwner) {
    effect_fixture_at(shared, path, channel, channel + 1, primary, target).await
}

pub(super) async fn effect_fixture_at(
    shared: &Arc<SharedData>,
    path: &Path,
    channel: u64,
    message: u64,
    primary: bool,
    target: serde_json::Value,
) -> (Fixture, settlement::AttemptId, EffectOwner) {
    effect_fixture_with_context(shared, path, channel, message, primary, target, None).await
}

pub(super) async fn effect_fixture_with_context(
    shared: &Arc<SharedData>,
    path: &Path,
    channel: u64,
    message: u64,
    primary: bool,
    target: serde_json::Value,
    context: Option<serde_json::Value>,
) -> (Fixture, settlement::AttemptId, EffectOwner) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path.with_extension("jsonl"), "").unwrap();
    effect_fixture_on_transcript(shared, path, channel, message, primary, target, context).await
}

pub(super) async fn effect_fixture_on_transcript(
    shared: &Arc<SharedData>,
    path: &Path,
    channel: u64,
    message: u64,
    primary: bool,
    target: serde_json::Value,
    context: Option<serde_json::Value>,
) -> (Fixture, settlement::AttemptId, EffectOwner) {
    use super::native_redesign_red::{r3_context, r3_keyed, r3_reserve_at};
    let transcript = path.with_extension("jsonl");
    let metadata = transcript.metadata().unwrap();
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
    let (id, key) = r3_reserve_at(
        shared,
        channel,
        (
            message,
            "한국어 원본 입력",
            context.or_else(|| r3_context(channel, message, "한국어 원본 입력", &source)),
        ),
        &format!("effect-{channel}"),
        &source,
        primary,
        true,
    )
    .await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source_for_tests(channel, &id, source, 1)
        .await
        .unwrap();
    r3_keyed(shared, channel, &id, &key).await;
    let owner = owners.channel(channel).await.unwrap();
    let ticket = owner.lock().await.native_ticket(&id).unwrap();
    let fixture = Fixture {
        history: crate::services::tui_input::human_frame::history::v2::Registry::at(
            path.to_path_buf(),
        ),
        ticket,
        input: serde_json::Value::Null,
    };
    (fixture, id, owner)
}

pub(super) async fn exact_member(
    owner: &EffectOwner,
    attempt: &settlement::AttemptId,
    input: &Fixture,
    end: u64,
    through: u64,
) {
    use sha2::{Digest, Sha256};
    let mut store = owner.lock().await;
    let bound = store
        .settlement()
        .attempt(attempt)
        .unwrap()
        .phase
        .source()
        .unwrap();
    let receipt = settlement::Receipt {
        source: bound.source.clone(),
        generation: bound.generation,
        kind: settlement::ReceiptKind::User,
        row: 0,
        end,
    };
    let frame = hex::encode(Sha256::digest("한국어 원본 입력".as_bytes()));
    assert!(
        store
            .record_exact_receipt(attempt, &input.ticket, receipt, "own", &frame, through)
            .await
            .unwrap()
    );
}

async fn effect_owner(shared: &SharedData, channel: u64) -> EffectOwner {
    shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .channel(channel)
        .await
        .unwrap()
}

async fn assert_retired(
    owner: &EffectOwner,
    id: &settlement::AttemptId,
    disposition: settlement::Disposition,
) {
    let store = owner.lock().await;
    assert!(matches!(store.settlement().attempt(id).unwrap().phase,
        settlement::AttemptPhase::Retired { disposition: actual, .. } if actual == disposition));
    assert_eq!(store.settlement().pending_effects().count(), 0);
}

fn effect_target(root: &Path) -> serde_json::Value {
    serde_json::json!({"host":"herdr","owner":"fixture-pane","root":root,"execution_nonce":NONCE})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_effects_db_wait_and_late_ack_isolated_pg() {
    use super::native_redesign_red::{r3_boot, stop_shared};
    use crate::db::dispatched_sessions::{
        hosted_execution::{HostedExecution, HostedOwner, SourceRef},
        rotation_selector::{SelectorClear, capture_selector_pg, clear_selector_pg},
    };
    use crate::services::discord::turn_finalizer::native_effects::NativeEffectPorts;
    use crate::services::turn_orchestrator::native_settlement::{
        EffectClaim, EffectConfirmation, Refusal, StoreError,
    };
    let runtime = crate::config::TestRuntimeRootGuard::new();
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
            assert!(NativeEffectPorts::new(&shared).drive(&owner, &id).await?);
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
                serenity::model::id::UserId::new(7),
                serenity::model::id::MessageId::new(initial_channel + 1),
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

pub(super) async fn commit_fixture_effect(
    pool: &sqlx::PgPool,
    owner: &EffectOwner,
    id: &settlement::AttemptId,
    fixture: &Fixture,
    body: Option<&str>,
    disposition: Disposition,
) {
    use crate::services::discord::turn_finalizer::native_effects::capture_evidence;
    let evidence = super::completion::proof_in(fixture, &id.namespace, body, disposition.clone());
    exact_member(
        owner,
        id,
        fixture,
        evidence.membership_range.unwrap().1,
        evidence.range.1,
    )
    .await;
    let revision = if disposition == Disposition::Executed {
        let channel = fixture.ticket.channel_id;
        let message = fixture.ticket.key.primary().unwrap();
        Some(
            crate::db::session_transcripts::capture_native_transcript_revision(
                pool,
                &crate::db::turns::discord_turn_id(channel, message),
                &channel.to_string(),
            )
            .await
            .unwrap(),
        )
    } else {
        None
    };
    let mut state = owner.lock().await;
    let (command, capture) = capture_evidence(
        state.settlement().attempt(id).unwrap(),
        id,
        &evidence,
        None,
        revision,
        true,
    )
    .unwrap();
    if body.is_some_and(|body| body.len() > 1024 * 1024) {
        assert!(serde_json::to_vec(&capture).unwrap().len() < 16 * 1024);
    }
    state
        .publish_effect(id.clone(), command, capture)
        .await
        .unwrap();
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
    let persistence = crate::services::discord::queue_dispatch::persistence_context(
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

async fn effect_step(
    shared: &Arc<SharedData>,
    owner: &EffectOwner,
    id: &settlement::AttemptId,
) -> Result<Option<settlement::EffectStep>, String> {
    crate::services::discord::turn_finalizer::native_effects::NativeEffectPorts::new(shared)
        .dispatch(&mut *owner.lock().await, id)
        .await
}

async fn replay_released_leases(pool: &sqlx::PgPool) {
    use super::native_redesign_red::r3_boot;
    use crate::services::discord::{
        queue_persistence_context,
        runtime_store::durable_probe::{Plan, Step, Watch},
        turn_finalizer::native_effects::NativeEffectPorts,
    };
    use crate::services::turn_orchestrator::native_settlement::EffectStep;
    use serenity::model::id::{MessageId, UserId};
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
        assert_eq!(
            effect_step(&shared, &owner, &id).await.unwrap(),
            Some(EffectStep::TerminalReceipt)
        );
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
            assert!(effect_step(&shared, &owner, &id).await.is_err());
            assert_eq!(failed_ack.count(Step::CreateTemp), 1);
            assert_eq!(owner.lock().await.settlement().revision(), revision);
            drop(failed_ack);
            drop(owner);
            drop(shared);
            shared = r3_boot(&root, &authority, pool, 1);
            owner = effect_owner(&shared, channel).await;
        }
        assert_eq!(
            effect_step(&shared, &owner, &id).await.unwrap(),
            Some(EffectStep::Projection)
        );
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
            let port = NativeEffectPorts::new(&shared);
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
            assert!(effect_step(&absent, &owner, &id).await.is_err());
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
        let port = NativeEffectPorts::new(&shared);
        let mut store = owner.lock().await;
        assert_eq!(
            port.dispatch(&mut *store, &id).await.unwrap(),
            Some(EffectStep::ReleaseLease)
        );
        assert_eq!(
            port.dispatch(&mut *store, &id).await.unwrap(),
            Some(EffectStep::QueueEligible)
        );
        assert_eq!(port.dispatch(&mut *store, &id).await.unwrap(), None);
        assert!(store.settlement().queue_eligible(&id));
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
    use super::native_receipt_tests::{note_accepted, shows_stopped};
    use super::native_redesign_red::r3_boot;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
    let now_ms = chrono::Utc::now().timestamp_millis();
    for (index, age_ms) in [21 * 86_400_000, 1_000].into_iter().enumerate() {
        let channel = 9054400 + index as u64;
        let message = ((now_ms - age_ms - 1_420_070_400_000) as u64) << 22 | 19;
        let target = effect_target(&root);
        bound_herdr_session(&shared, channel, &target).await;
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
    use super::native_redesign_red::{r3_boot, r3_keyed, r3_reserve_at, stop_shared};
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
    bound_herdr_session(&shared, channel, &target).await;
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
        .bind_source_for_tests(channel, &next, source.clone(), 1)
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
    use super::native_redesign_red::{r3_boot, r3_keyed, r3_reserve_at};
    use serde_json::json;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = r3_boot(&root, &authority, &pool, 1);
    let channel = 84_680_049;
    let frames = root.join("runtime/stopped.json");
    let target = effect_target(&root);
    bound_herdr_session(&shared, channel, &target).await;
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
        .bind_source_for_tests(channel, &next, source.clone(), 1)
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
    use super::native_redesign_red::{r3_keyed, r3_reserve_at};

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
    let owner = super::native_redesign_red::r3_channel(shared, channel).await;
    crate::services::discord::turn_finalizer::active_supply::cancel_captured(&owner, id)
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
        target,
        provider: "claude".into(),
        session_id: "native".into(),
        transcript,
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
    use super::native_redesign_red::{r3_boot, r3_channel};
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
    bound_herdr_session(&shared, channel, &current.target).await;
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
        crate::services::discord::turn_finalizer::native_effects::port_for_tests(
            channel,
            shared.clone(),
            bindings,
        )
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
