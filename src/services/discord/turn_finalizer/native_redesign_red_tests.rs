use super::*;
use crate::services::discord::runtime_store::durable_publish::flush_probe::{
    Gate, Plan, Step, Watch,
};
use crate::services::discord::turn_finalizer::native_prepare::{self, Handle};
use crate::services::tui_input::human_frame::history::v2::Registry;
use crate::services::tui_input::human_frame::history::v2::native_delivery::{
    Delivered, boot_custody_records,
};
use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const NS: &str = "native-fixture";
const FRAME: &str = "한국어 원본 입력";
const PASSIVE: usize = 6_816;

struct ReleasePublish(Arc<Gate>);

impl Drop for ReleasePublish {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn file_id(path: &Path) -> [u64; 2] {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).unwrap();
    [meta.dev(), meta.ino()]
}

fn attempt_input(dir: &Path, channel: u64, message: u64, execution: &str) -> Value {
    let transcript = dir.join(format!("{channel}-{message}-{execution}.jsonl"));
    if !transcript.exists() {
        std::fs::write(&transcript, "native input\n").unwrap();
    }
    json!({"identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
        "attempt":{"nonce":format!("attempt-{channel}-{message}-{execution}"),"provider":"claude",
            "target":{"host":"herdr","owner":"fixture-pane","execution_nonce":execution},
            "source":{"kind":"existing","session_id":"native","transcript":transcript,
                "file":file_id(&transcript),"offset":0}},
        "original":{"author_id":7},"payload":{"frame":FRAME}})
}

fn attempt(
    history: &Registry,
    dir: &Path,
    channel: u64,
    message: u64,
    execution: &str,
) -> Result<Fixture, String> {
    let input = attempt_input(dir, channel, message, execution);
    history.prepare(NS, &input)?;
    let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
    let ticket = crate::services::tui_input::human_frame::history::v2::native::Ticket {
        key: key.clone(),
        channel_id: channel,
        source: Some(history.source(NS, &key)?),
        extra: Default::default(),
        owning_episode: Some(
            crate::services::tui_input::human_frame::history::v2::native::Episode {
                user_message_id: message,
                turn_nonce: format!("episode-{channel}-{message}"),
                generation: 1,
                extra: Default::default(),
            },
        ),
    };
    history.prepare_native(NS, &ticket)?;
    Ok(Fixture {
        history: history.clone(),
        ticket,
        input,
    })
}

fn settle(f: &Fixture) -> Result<(), String> {
    let transcript = &f.ticket.source.as_ref().unwrap().transcript;
    let row = format!("own-{}", f.ticket.channel_id);
    f.history
        .receipt(
            NS,
            &f.ticket.key,
            (transcript, 0, "user", Some(&row), FRAME),
        )
        .filter(|accepted| *accepted)
        .ok_or("receipt refused")?;
    f.history.note_native_any_key(NS, &f.ticket)?;
    let outcome = Fixture::outcome(Disposition::Executed);
    f.history.record_native_outcome(NS, &f.ticket, &outcome)?;
    f.history.ack_native_cleanup(NS, &f.ticket, &outcome)?;
    Ok(())
}

fn seed_passive(history: &Registry, path: &Path, dir: &Path, count: usize) {
    let input = attempt_input(dir, 1, 1, "seed");
    history.prepare("seed", &input).unwrap();
    history
        .project(
            &json!({"namespace":"seed","terminal_identities":[{"identity":input["identity"]}]}),
        )
        .unwrap();
    let snapshot = history.json().unwrap();
    let mut passive = snapshot["passive"].as_array().unwrap().clone();
    let template = passive
        .iter()
        .find(|p| p["registration"]["namespace"] == "seed")
        .unwrap()
        .clone();
    passive.extend((0..count).map(|i| {
        let mut copy = template.clone();
        let nonce = json!(format!("seed-{i}"));
        copy["registration"]["key"]["attempt"]["nonce"] = nonce.clone();
        copy["registration"]["key"]["identity"]["primary"] = json!(i);
        copy["entry"]["id"] = nonce;
        copy
    }));
    let raw = format!(
        "{{\"version\":{},\"live\":{},\"planned\":{},\"passive\":{}}}",
        snapshot["version"],
        snapshot["live"],
        snapshot["planned"],
        Value::Array(passive)
    );
    let staged = path.with_extension("seeded");
    std::fs::write(&staged, raw).unwrap();
    std::fs::rename(&staged, path).unwrap();
}

fn latch(path: &Path) -> (Arc<Gate>, Watch, ReleasePublish) {
    let gate = Arc::new(Gate::default());
    let watch = Watch::new(
        path,
        Plan {
            block: Some(gate.clone()),
            ..Plan::default()
        },
    );
    (gate.clone(), watch, ReleasePublish(gate))
}

async fn entered(gate: &Arc<Gate>) -> bool {
    let gate = gate.clone();
    await_within(
        tokio::task::spawn_blocking(move || gate.wait_entered(WAIT_CAP)),
        WAIT_CAP,
    )
    .await
    .unwrap()
}

fn published_bytes(watch: &Watch) -> usize {
    watch
        .events()
        .iter()
        .filter(|event| event.step == Step::ParentSync && event.ok)
        .map(|event| event.target_bytes.as_ref().map_or(0, String::len))
        .sum()
}

fn channel_batch(f: &Fixture) -> Observation {
    let mut batch = b2b_batch(f);
    let source = f.ticket.source.as_ref().unwrap();
    let scoped: Vec<_> = f
        .history
        .native_evidence_registrations_for_test()
        .unwrap()
        .into_iter()
        .filter(|r| {
            r.ticket.channel_id == f.ticket.channel_id
                && r.ticket
                    .source
                    .as_ref()
                    .is_none_or(|s| s.transcript == source.transcript)
        })
        .collect();
    let mut facts =
        crate::services::tui_o::writer::input_facts::InputFacts::open(batch.binding.clone())
            .unwrap();
    facts.observe_native().unwrap();
    facts.poll(u64::MAX).unwrap();
    batch.registrations_fingerprint =
        crate::services::tui_o::writer::input_facts::native::registrations_fingerprint(&scoped)
            .unwrap();
    batch.evidence = facts.native_evidence(&scoped).unwrap();
    batch
}

type Probe = (String, tokio::task::JoinHandle<Result<(), String>>);

fn blocking(name: &str, op: impl FnOnce() -> Result<(), String> + Send + 'static) -> Probe {
    (name.into(), tokio::task::spawn_blocking(op))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "native-redesign RED — GREEN at P6"]
async fn r1_shared_history_publish_latch_of_one_channel_holds_no_other_channel() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let dir = runtime.path().join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let history = Registry::runtime().unwrap();
    let path = dir.join("injected_frames.json");
    let channel = |n: u64| 9_050_100 + n;
    let a = attempt(&history, &dir, channel(0), channel(0) + 1, "incarnation-1").unwrap();
    let d = attempt(&history, &dir, channel(3), channel(3) + 1, "incarnation-1").unwrap();
    let shared = b2b_shared(None);
    let (d_key, d_actor) = b2b_active(&d, &shared).await;
    b2b_row(&d);
    shared.turn_finalizer.register_start(
        d_key,
        ProviderKind::Claude,
        RelayOwnerKind::None,
        &shared,
    );
    let custody = await_within(
        Handle::prepare(
            &shared,
            d_key,
            Some(d_actor),
            history.clone(),
            NS.into(),
            d.ticket.clone(),
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    history.note_native_any_key(NS, &d.ticket).unwrap();
    seed_passive(&history, &path, &dir, PASSIVE);

    let (gate, watch, release) = latch(&path);
    let latched = {
        let (history, ticket) = (history.clone(), a.ticket.clone());
        tokio::task::spawn_blocking(move || history.note_native_any_key(NS, &ticket))
    };
    assert!(
        entered(&gate).await,
        "A's publish never reached its fsync latch"
    );
    let follow = {
        let a_source = a.ticket.source.clone().unwrap();
        let (history, key) = (history.clone(), a.ticket.key.clone());
        blocking("A follow-up receipt", move || {
            history
                .receipt(
                    NS,
                    &key,
                    (&a_source.transcript, 0, "user", Some("own-a"), FRAME),
                )
                .filter(|accepted| *accepted)
                .map(drop)
                .ok_or_else(|| "A follow-up receipt refused".to_string())
        })
    };
    let mut probes = Vec::new();
    for (name, n) in [("B", 1), ("C", 2)] {
        let (history, dir) = (history.clone(), dir.clone());
        probes.push(blocking(name, move || {
            settle(&attempt(
                &history,
                &dir,
                channel(n),
                channel(n) + 1,
                "incarnation-1",
            )?)
        }));
    }
    for (name, n) in [("E", 4), ("F", 5), ("G", 6), ("H", 7)] {
        let (history, dir) = (history.clone(), dir.clone());
        probes.push(blocking(name, move || {
            attempt(&history, &dir, channel(n), channel(n) + 1, "incarnation-1").map(drop)
        }));
    }
    let clear = {
        let shared = shared.clone();
        tokio::spawn(async move {
            crate::services::discord::mailbox_clear_channel(
                &shared,
                &ProviderKind::Claude,
                d_key.channel_id,
            )
            .await
        })
    };
    let held = poll_within(
        async || {
            let pending: Vec<&str> = probes
                .iter()
                .filter(|(_, task)| !task.is_finished())
                .map(|(name, _)| name.as_str())
                .chain((!clear.is_finished()).then_some("D /clear"))
                .collect();
            if pending.is_empty() {
                Ok(())
            } else {
                Err(format!("pending while A is latched: {pending:?}"))
            }
        },
        WAIT_CAP,
        "independent channels under A's publish latch",
    )
    .await;
    let follow_overtook = follow.1.is_finished();
    drop(release);
    drop(watch);
    assert!(await_within(latched, WAIT_CAP).await.unwrap().is_ok());
    let mut after = Vec::new();
    for (name, task) in probes.into_iter().chain([follow]) {
        after.push((name, await_within(task, WAIT_CAP).await.unwrap()));
    }
    let cleared = await_within(clear, WAIT_CAP).await.unwrap();
    drop(custody);
    assert!(
        after.iter().all(|(_, result)| result.is_ok()),
        "setup: an operation failed even after A's latch opened: {after:?}"
    );
    assert!(
        !follow_overtook,
        "A's follow-up became durable before A's unconfirmed commit"
    );
    assert!(
        held.is_ok()
            && !cleared.persistence.failed.contains(&"native_input")
            && !cleared.persistence.count_unknown,
        "A's latched publish held other channels: {held:?}; D /clear failed={:?} count_unknown={}",
        cleared.persistence.failed,
        cleared.persistence.count_unknown
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "native-redesign RED — GREEN at P6"]
async fn r2_finalizer_db_wait_of_one_channel_holds_no_other_native_settlement_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let dir = runtime.path().join("runtime");
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let history = Registry::runtime().unwrap();
    let shared = b2b_shared(Some(pool.clone()));
    let fixtures: Vec<_> = (0..3)
        .map(|n| {
            let channel = 9_050_200 + n;
            attempt(&history, &dir, channel, channel + 1, "incarnation-1").unwrap()
        })
        .collect();
    let mut work = Vec::new();
    for f in &fixtures {
        let (key, actor) = b2b_active(f, &shared).await;
        b2b_row(f);
        let prepared =
            NativePrepared::capture(&history, NS, f.ticket.clone(), key, Some(actor), &shared)
                .await
                .unwrap();
        prepared.any_key(&history).unwrap();
        let batch = channel_batch(f);
        let target = &f.ticket.source.as_ref().unwrap().target;
        let cleanup = prepared
            .admit(&batch, &batch, 0, target, &history, &shared)
            .await
            .unwrap();
        work.push((key, cleanup));
    }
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
    let submit = |cleanup: NativeCleanup| {
        let (shared, history) = (shared.clone(), history.clone());
        tokio::spawn(async move {
            loop {
                match shared
                    .turn_finalizer
                    .submit_native(cleanup.clone(), history.clone(), shared.clone())
                    .await
                {
                    Err(error) if Registry::is_native_control_busy(&error) => {
                        tokio::task::yield_now().await
                    }
                    result => break result,
                }
            }
        })
    };
    let mut work = work.into_iter();
    let a = submit(work.next().unwrap().1);
    poll_within(
        async || {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()
                 AND wait_event_type = 'Lock' AND query LIKE 'INSERT INTO turns%'",
            )
            .fetch_one(&pool)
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
    .fetch_one(&pool)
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
    pool.close().await;
    db.drop().await;
    assert_eq!(
        a,
        Ok(true),
        "setup: A's cleanup failed after its DB latch opened"
    );
    assert!(
        after.iter().all(|(_, result)| *result == Ok(true)),
        "setup: a cleanup failed after A's DB latch opened: {after:?}"
    );
    assert!(
        held.is_ok() && committed == 2,
        "A's DB wait held the finalizer: {held:?}; receipts committed meanwhile: {committed}/2"
    );
}

#[tokio::test]
#[ignore = "native-redesign RED — GREEN at P6"]
async fn r3_not_sent_sibling_never_contests_the_absorbed_attempt_across_restart_pg() {
    use std::io::Write;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let mut shared = b2b_shared(Some(pool.clone()));
    let channel = 9_050_301u64;
    let namespace = format!("claude/{}", shared.token_hash);
    let frames = root.join("injected_frames.json");
    let target =
        |execution| json!({"host":"herdr", "owner":"fixture-pane", "execution_nonce":execution});
    let a = Fixture::at_namespace(
        frames.clone(),
        channel,
        channel + 1,
        false,
        target("incarnation-0"),
        &namespace,
    );
    a.history
        .native_not_sent_blocking(&namespace, &a.ticket)
        .unwrap();
    let b = Fixture::at_namespace(
        frames.clone(),
        channel,
        channel + 1,
        false,
        target("incarnation-1"),
        &namespace,
    );
    let source = b.ticket.source.as_ref().unwrap();
    let pasted = format!("<pasted_content id=\"abcd\">\n{FRAME}\n</pasted_content id=\"abcd\">");
    let queue =
        |operation| json!({"type":"queue-operation", "operation":operation, "sessionId":"native"});
    let mut enqueue = queue("enqueue");
    enqueue["content"] = json!(pasted);
    let mut absorbed = queue("remove");
    absorbed["content"] = json!(pasted);
    absorbed["reason"] = json!("absorbed_mid_turn");
    let slot = [
        queue("enqueue"),
        queue("dequeue"),
        json!({"type":"user", "uuid":"slot-turn", "sessionId":"native", "message":{"content":"slot turn"}}),
    ];
    let absorption = [
        enqueue,
        absorbed,
        json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{
            "type":"queued_command", "prompt":pasted, "commandMode":"prompt", "origin":{"kind":"human"}}}),
        json!({"type":"assistant", "uuid":"own-answer", "sessionId":"native", "apiBlockIndex":0,
            "message":{"id":"own-answer", "role":"assistant", "stop_reason":"end_turn",
                "content":[{"type":"text", "text":"the absorbed answer"}]}}),
        json!({"type":"system", "subtype":"turn_duration"}),
    ];
    let mut transcript = std::fs::File::create(&source.transcript).unwrap();
    for row in slot {
        writeln!(transcript, "{row}").unwrap();
    }
    b.history
        .note_native_any_key(&namespace, &b.ticket)
        .unwrap();
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    native_prepare::BootInputs::prepare_off_worker(root.clone(), 2)
        .await
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();
    let mut capture = SupplyCapture::new(&b, &root.join("writer"), true);
    capture.poll(&shared).await;
    for row in absorption {
        writeln!(transcript, "{row}").unwrap();
    }
    capture.poll(&shared).await;

    let receipts: Vec<String> = b
        .history
        .native_evidence_registrations_for_test()
        .unwrap()
        .iter()
        .filter(|r| r.ticket == b.ticket)
        .flat_map(|r| r.receipts.clone())
        .collect();
    let results = [&a, &b]
        .iter()
        .filter_map(|f| {
            f.history
                .native_settlement(&namespace, &f.ticket)
                .unwrap()
                .outcome
        })
        .collect::<Vec<_>>();
    let refused = boot_custody_records(&frames, "claude")
        .unwrap()
        .into_iter()
        .filter(|r| {
            r["settlement"]["not_sent"] == true
                && r["settlement"]["ticket"]["channel_id"] == channel
        })
        .count();
    let delivered = Delivered::read(&frames, "claude")
        .unwrap()
        .contains(channel, channel + 1);
    pool.close().await;
    db.drop().await;
    assert!(
        receipts.iter().any(|row| row == "own-command"),
        "B's writer-confirmed receipt was refused beside the NotSent sibling A: receipts={receipts:?}"
    );
    assert_eq!(results.len(), 1, "one result for the original: {results:?}");
    assert_eq!(results[0].disposition, Disposition::Executed);
    assert!(
        delivered && refused == 0,
        "an InputNotSent notice stands for a delivered original: delivered={delivered} refused={refused}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "native-redesign RED — GREEN at P6"]
async fn handler_cost_and_latch_are_independent_of_another_channels_passive() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let measure = |name: &str, passive: usize| -> (Registry, PathBuf, Fixture, usize) {
        let dir = runtime.path().join("runtime").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("injected_frames.json");
        let history = Registry::at(path.clone());
        let b = attempt(&history, &dir, 9_050_401, 9_050_402, "incarnation-1").unwrap();
        if passive > 0 {
            seed_passive(&history, &path, &dir, passive);
        }
        let watch = Watch::new(runtime.path(), Plan::default());
        settle(&b).unwrap();
        let bytes = published_bytes(&watch);
        (history, path, b, bytes)
    };
    let (_, _, _, alone) = measure("alone", 0);
    let (history, path, b, beside) = measure("beside", PASSIVE);
    let a = attempt(
        &history,
        path.parent().unwrap(),
        9_050_403,
        9_050_404,
        "incarnation-1",
    )
    .unwrap();
    let (gate, watch, release) = latch(&path);
    let latched = {
        let (history, ticket) = (history.clone(), a.ticket.clone());
        tokio::task::spawn_blocking(move || history.note_native_any_key(NS, &ticket))
    };
    assert!(
        entered(&gate).await,
        "A's publish never reached its fsync latch"
    );
    let read = {
        let (history, ticket) = (history.clone(), b.ticket.clone());
        tokio::task::spawn_blocking(move || history.try_native_settlement(NS, &ticket).map(drop))
    };
    let small = poll_within(
        async || {
            if read.is_finished() {
                Ok(())
            } else {
                Err("B's read is pending behind A's latch".to_string())
            }
        },
        WAIT_CAP,
        "B's read under A's publish latch",
    )
    .await;
    drop(release);
    drop(watch);
    assert!(await_within(latched, WAIT_CAP).await.unwrap().is_ok());
    let read = await_within(read, WAIT_CAP).await.unwrap();
    assert!(alone > 0, "setup: B's settlement published nothing");
    assert!(
        beside < alone * 2 && small.is_ok() && read.is_ok(),
        "B's handler published {beside} bytes beside {PASSIVE} foreign passive entries vs {alone} alone; \
         B's read under A's latch: wait={small:?} result={read:?}"
    );
}
