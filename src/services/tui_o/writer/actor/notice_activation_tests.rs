use super::*;

#[path = "notice_absorbed_tests.rs"]
mod absorbed;
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::tui_prompt_dedupe::binding_events as p5;

type Run = tokio::task::JoinHandle<Option<crate::services::tui_o::writer::deliver::StopCause>>;

/// Production derives notices only on a confirmed channel, and these tests share `CHANNEL`.
static TURNS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn source_of(path: &std::path::Path) -> crate::services::tui_o::shadow::SourceId {
    crate::services::tui_o::shadow::binding_reader::source_id_for("native", path).unwrap()
}

fn begin(runtime: &std::path::Path, path: &std::path::Path, logical: &str) -> (OStore, impl Sized) {
    let source = source_of(path);
    let binding = bind(
        runtime,
        CHANNEL,
        &source,
        logical,
        "73320000000000000000000000000095",
    );
    let o = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime)
        .unwrap()
        .unwrap();
    era(&o, &source);
    (o, binding)
}

/// The previous build captured and delivered without any notice projection.
async fn old_build(o: &OStore, port: &Arc<Port>) {
    let mut actor = host(o, port.clone(), Alarms::default(), u64::MAX);
    *actor.deriver_mut_for_test() = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    resume(&mut actor);
    actor.read_sources_for_test();
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    actor.deliver_owed_for_test(&progress).await;
}

/// A notice the legacy hook posted for `prompt`.
fn legacy(port: &Port, prompt: &str) -> u64 {
    let mut messages = port.messages.lock().unwrap();
    let id = 1000 + messages.len() as u64;
    messages.push(SeenMessage {
        id,
        author_id: 42,
        content: crate::services::discord::input_notice_content(prompt).unwrap(),
    });
    id
}

fn notice(prompt: &str) -> String {
    crate::services::discord::input_notice_content(prompt).unwrap()
}

/// Runs the production actor loop with the production deriver until `stop` is sent.
fn spawn(o: &OStore, port: Arc<Port>) -> (watch::Sender<bool>, Run) {
    let store = o
        .open_channel(&o.read_era().unwrap().unwrap(), CHANNEL)
        .unwrap()
        .unwrap();
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let writer = ChannelWriter::new(store, gate, port, Lease, Alarms::default());
    let bindings = Arc::new(ChannelBindingLog::new(CHANNEL, ShadowProvider::Claude));
    let (stop, stopped) = watch::channel(false);
    let run = tokio::spawn(crate::services::tui_o::writer::actor::run_channel_at(
        writer,
        ShadowProvider::Claude,
        bindings,
        stopped,
        chrono::Utc::now(),
    ));
    (stop, run)
}

async fn settle(port: &Port, posts: usize) {
    for _ in 0..3000 {
        if port.posts.lock().unwrap().len() >= posts {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // Further polls must not add anything once the expected POSTs landed.
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
}

async fn finish((stop, run): (watch::Sender<bool>, Run)) {
    stop.send_replace(true);
    run.await.unwrap();
}

fn notices(o: &OStore) -> crate::services::tui_o::store::ledger::input_notices::NoticeState {
    let store = o
        .open_channel(&o.read_era().unwrap().unwrap(), CHANNEL)
        .unwrap()
        .unwrap();
    store.ledger().input_notices().clone()
}

fn debt_candidates(
    state: &crate::services::tui_o::store::ledger::input_notices::NoticeState,
    id: &str,
) -> Option<Vec<u64>> {
    let key = input_key(id);
    let (record, _) = (state.evidence.iter()).find(|(_, e)| e.unit_key.as_ref() == Some(&key))?;
    Some(state.unresolved.get(record)?.candidates.clone())
}

fn append_value(path: &std::path::Path, value: serde_json::Value) {
    append(path, format!("{value}\n").as_bytes());
}

fn queued_command(
    physical_uuid: &str,
    source_uuid: &str,
    prompt: &str,
    mode: &str,
    origin: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": "attachment",
        "uuid": physical_uuid,
        "sessionId": "native",
        "renderedRole": "system",
        "isSidechain": false,
        "attachment": {
            "type": "queued_command",
            "commandMode": mode,
            "origin": {"kind": origin},
            "humanTurn": true,
            "source_uuid": source_uuid,
            "delivery_id": format!("delivery-{physical_uuid}"),
            "prompt": prompt
        }
    })
}

async fn capture_and_deliver(actor: &mut Host) {
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    actor.deliver_owed_for_test(&progress).await;
    assert!(!actor.writer_for_test().is_stopped());
}

#[tokio::test(start_paused = true)]
async fn absorbed_human_command_posts_one_writer_notice_across_restart() {
    let _turns = TURNS.lock().await;
    // The hand-off check reads the migration record under the process runtime root.
    let guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = guard.path();
    let path = runtime.join("native.jsonl");
    std::fs::write(&path, b"").unwrap();
    let (o, _binding) = begin(runtime, &path, "absorbed-notice-pane");
    let port = Arc::new(Port::default());
    let _confirmed = TestConfirmation::new(CHANNEL);
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    start_migration(&mut actor);
    resume(&mut actor);
    assert!(crate::services::tui_o::writer::input_notices::writer_posts(
        CHANNEL,
        ShadowProvider::Claude
    ));

    let prompt = "질문 하나 더";
    let command = queued_command("attachment-id", "input-id", prompt, "prompt", "human");
    assert!(!command.to_string().contains("\"user\""));
    append_value(
        &path,
        serde_json::json!({
            "type": "queue-operation", "operation": "enqueue", "content": prompt
        }),
    );
    capture_and_deliver(&mut actor).await;
    assert!(port.posts.lock().unwrap().is_empty());

    append_value(&path, command);
    capture_and_deliver(&mut actor).await;
    assert_eq!(*port.posts.lock().unwrap(), [notice(prompt)]);
    assert_eq!(notice_evidence(&mut actor, &input_key("input-id")), 1);

    drop(actor);
    let mut restarted = host(&o, port.clone(), Alarms::default(), u64::MAX);
    resume(&mut restarted);
    capture_and_deliver(&mut restarted).await;
    assert_eq!(*port.posts.lock().unwrap(), [notice(prompt)]);
    let key = input_key("input-id");
    let ledger = restarted.writer_mut_for_test().store().ledger();
    let (_, saved) = ledger.latest_piece(&key, 0).expect("notice was prepared");
    assert!(matches!(
        saved.outcome,
        Some(crate::services::tui_o::store::ledger::PieceOutcome::Posted(
            _
        ))
    ));
    assert!(ledger.violation().is_none());
}

#[tokio::test(start_paused = true)]
async fn queued_command_and_user_with_the_same_input_id_share_one_notice() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    std::fs::write(&path, b"").unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "dual-notice-pane");
    let port = Arc::new(Port::default());
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    start_migration(&mut actor);
    resume(&mut actor);

    let prompt = "같은 문장";
    append(&path, &row("idle-first", prompt));
    capture_and_deliver(&mut actor).await;
    append_value(
        &path,
        queued_command("attachment-one", "idle-first", prompt, "prompt", "human"),
    );

    append_value(
        &path,
        queued_command("attachment-two", "command-first", prompt, "prompt", "human"),
    );
    capture_and_deliver(&mut actor).await;
    append(&path, &row("command-first", prompt));
    for (uuid, mode, origin) in [
        ("notification", "task-notification", "human"),
        ("machine", "prompt", "system"),
    ] {
        append_value(
            &path,
            queued_command(uuid, uuid, "excluded text", mode, origin),
        );
    }
    capture_and_deliver(&mut actor).await;
    assert_eq!(
        *port.posts.lock().unwrap(),
        [notice(prompt), notice(prompt)]
    );
    for id in ["idle-first", "command-first"] {
        assert_eq!(notice_evidence(&mut actor, &input_key(id)), 1);
    }

    drop(actor);
    let mut restarted = host(&o, port.clone(), Alarms::default(), u64::MAX);
    resume(&mut restarted);
    capture_and_deliver(&mut restarted).await;
    assert_eq!(port.posts.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn rerendered_notice_synced_collision_boots_and_drains_without_ledger_violation() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let (o, current, _binding) = rerender_fixture(runtime.path());
    let port = Arc::new(Port::default());
    let alarms = Alarms::default();
    let mut actor = host(&o, port.clone(), alarms.clone(), u64::MAX);
    start_migration(&mut actor);
    let mut raw = current.raw_record.clone();
    raw.push(b'\n');
    actor
        .writer_mut_for_test()
        .store()
        .append_spool(
            &crate::services::tui_o::shadow::CaptureBatch {
                source: current.record.source.clone(),
                records: vec![crate::services::tui_o::shadow::CapturedRecord {
                    start: current.record.start,
                    end: current.record.end,
                    line: current.raw_record.clone(),
                }],
                captured_through: current.record.end,
            },
            &hex::encode(Sha256::digest(&raw)),
        )
        .unwrap();
    let mut original = current.clone();
    original.payload = Some(OLD_NOTICE_PAYLOAD.into());
    for input in [original.clone(), current] {
        actor
            .writer_mut_for_test()
            .store()
            .append_ledger(LedgerEntry::InputNotice {
                entry: Box::new(NoticeEntry::Materialized {
                    evidence: Box::new(input),
                }),
            })
            .unwrap();
    }
    drop(actor);
    let before = std::fs::read(notice_ledger(runtime.path())).unwrap();
    let _confirmed = TestConfirmation::new(CHANNEL);
    for _ in 0..2 {
        crate::services::tui_o::writer::boot::capture();
        let actor = host(&o, port.clone(), alarms.clone(), u64::MAX);
        assert!(
            !actor.writer_for_test().is_stopped(),
            "a synced renderer collision must recover at writer construction"
        );
        let (writer, bindings) = actor.into_writer_and_bindings_for_test();
        let (stop, stopped) = watch::channel(false);
        let (cause, ()) = tokio::join!(
            crate::services::tui_o::writer::actor::run_channel_at(
                writer,
                ShadowProvider::Claude,
                bindings,
                stopped,
                chrono::Utc::now(),
            ),
            async {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                stop.send_replace(true);
            }
        );
        assert!(cause.is_none(), "{cause:?}");
        let events = crate::services::tui_o::writer::boot::events();
        assert!(
            events
                .iter()
                .any(|e| e.stage == "first_drain" && e.status == "ok"),
            "{events:?}"
        );
        assert!(!events.iter().any(|e| e.status == "stopped"), "{events:?}");
    }
    assert_eq!(*port.posts.lock().unwrap(), [OLD_NOTICE_PAYLOAD]);
    assert!(alarms.0.lock().unwrap().is_empty());
    let after = std::fs::read(notice_ledger(runtime.path())).unwrap();
    assert!(
        after.starts_with(&before),
        "recovery must not remove or rewrite synced evidence"
    );
    let state = notices(&o);
    assert_eq!(state.evidence.values().next(), Some(&original));
    let rows: Vec<serde_json::Value> = String::from_utf8(after)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        rows.iter()
            .filter(|row| row["entry"]["entry"]["kind"] == "materialized")
            .count(),
        2
    );
}

#[tokio::test(start_paused = true)]
async fn first_activation_freezes_the_gap_before_resume_and_notices_each_new_input_once() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    let old = [row("old", "old input"), body("old-body", "old answer")].concat();
    std::fs::write(&path, &old).unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "activation-pane");
    let port = Arc::new(Port::default());
    legacy(&port, "old input");
    // The old hook announced a queued input while the previous turn ran, before its answer.
    let announced = legacy(&port, "announced gap input");
    old_build(&o, &port).await;
    assert_eq!(*port.posts.lock().unwrap(), ["old answer"]);
    // The queued input's row lands after the old writer stopped; the next one had no hook at all.
    append(&path, &row("gap", "announced gap input"));
    append(&path, &row("silent", "silent gap input"));
    append(&path, &body("gap-body", "gap answer"));
    let frozen_upper = std::fs::metadata(&path).unwrap().len();

    let _confirmed = TestConfirmation::new(CHANNEL);
    let first = spawn(&o, port.clone());
    settle(&port, 3).await;
    append(&path, &row("after", "input after activation"));
    settle(&port, 4).await;
    finish(first).await;
    let posted = port.posts.lock().unwrap().clone();
    assert_eq!(posted.len(), 4, "{posted:?}");
    assert_eq!(posted[0], "old answer");
    for (expected, count) in [
        (notice("silent gap input"), 1),
        ("gap answer".into(), 1),
        (notice("input after activation"), 1),
        (notice("announced gap input"), 0),
    ] {
        assert_eq!(posted.iter().filter(|p| **p == expected).count(), count);
    }
    let state = notices(&o);
    let snapshot = state.migration.clone().unwrap();
    assert_eq!(
        snapshot.sources,
        [MigrationSource {
            source: source_of(&path),
            lower: old.len() as u64,
            upper: frozen_upper,
            prefix_hash: hex::encode(Sha256::digest(&old)),
        }]
    );
    assert_eq!(
        debt_candidates(&state, "gap"),
        Some(vec![announced]),
        "an announced gap input stays migration debt, never reposted nor settled"
    );
    assert_eq!(state.unresolved.len(), 1);
    assert!(state.imported.is_empty());

    let again = spawn(&o, port.clone());
    settle(&port, 5).await;
    finish(again).await;
    assert_eq!(
        port.posts.lock().unwrap().len(),
        4,
        "a restart re-posts no notice or Body"
    );
    assert_eq!(
        notices(&o).migration.as_ref(),
        Some(&snapshot),
        "a later boot keeps the first frozen cohort"
    );
}

#[tokio::test(start_paused = true)]
async fn a_frozen_input_matching_only_an_older_inputs_notice_stays_debt_and_keeps_its_body() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    let old = [row("before", "same words"), body("old-body", "old answer")].concat();
    std::fs::write(&path, &old).unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "older-match-pane");
    let port = Arc::new(Port::default());
    // Only the input before the frozen lower was ever announced.
    let older = legacy(&port, "same words");
    old_build(&o, &port).await;
    append(&path, &row("gap", "same words"));
    append(&path, &body("gap-body", "gap answer"));

    let _confirmed = TestConfirmation::new(CHANNEL);
    for _ in 0..2 {
        let run = spawn(&o, port.clone());
        settle(&port, 2).await;
        finish(run).await;
        assert_eq!(*port.posts.lock().unwrap(), ["old answer", "gap answer"]);
        let state = notices(&o);
        assert_eq!(debt_candidates(&state, "gap"), Some(vec![older]));
        assert!(state.imported.is_empty());
    }
    let store = o
        .open_channel(&o.read_era().unwrap().unwrap(), CHANNEL)
        .unwrap()
        .unwrap();
    assert!(store.ledger().excluded(&input_key("gap")).is_none());
}

#[tokio::test(start_paused = true)]
async fn a_source_bound_before_the_freeze_joins_the_cohort_before_its_first_capture() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    std::fs::write(
        &path,
        [row("old", "old input"), body("old-body", "old answer")].concat(),
    )
    .unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "bound-pane");
    let port = Arc::new(Port::default());
    legacy(&port, "old input");
    old_build(&o, &port).await;
    // A new transcript is bound durably, its input announced, before any writer followed it.
    let next = runtime.path().join("next.jsonl");
    std::fs::write(&next, row("bound", "input on the new transcript")).unwrap();
    let _next_binding = bind(
        runtime.path(),
        CHANNEL,
        &source_of(&next),
        "bound-pane-next",
        "73320000000000000000000000000096",
    );
    let announced = legacy(&port, "input on the new transcript");

    let _confirmed = TestConfirmation::new(CHANNEL);
    let run = spawn(&o, port.clone());
    settle(&port, 1).await;
    append(&next, &row("later", "later input on the new transcript"));
    settle(&port, 2).await;
    finish(run).await;
    let posted = port.posts.lock().unwrap().clone();
    assert_eq!(
        posted,
        [
            "old answer".to_string(),
            notice("later input on the new transcript")
        ]
    );
    let state = notices(&o);
    let frozen = state.migration.clone().unwrap().sources;
    let bound = frozen.iter().find(|s| s.source == source_of(&next));
    assert_eq!(
        bound.map(|s| (s.lower, s.upper)),
        Some((0, row("bound", "input on the new transcript").len() as u64))
    );
    assert_eq!(debt_candidates(&state, "bound"), Some(vec![announced]));
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_binding_log_holds_the_first_freeze_and_resume_without_halting() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    std::fs::write(
        &path,
        [row("old", "old input"), body("old-body", "old answer")].concat(),
    )
    .unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "unreadable-log-pane");
    let port = Arc::new(Port::default());
    legacy(&port, "old input");
    old_build(&o, &port).await;
    append(&path, &row("gap", "gap input"));
    append(&path, &body("gap-body", "gap answer"));
    let log = (runtime.path())
        .join(crate::services::tui_prompt_dedupe::binding_events::BINDING_EVENTS_DIR)
        .join(format!("{CHANNEL}.log"));
    let intact = std::fs::read(&log).unwrap();
    append(&log, b"{unreadable\n");

    let _confirmed = TestConfirmation::new(CHANNEL);
    let run = spawn(&o, port.clone());
    settle(&port, 2).await;
    assert_eq!(
        *port.posts.lock().unwrap(),
        ["old answer"],
        "nothing past the old cursor is captured before the cohort is frozen"
    );
    std::fs::write(&log, &intact).unwrap();
    settle(&port, 3).await;
    finish(run).await;
    let posted = port.posts.lock().unwrap().clone();
    assert_eq!(posted.len(), 3, "{posted:?}");
    assert!(posted.contains(&notice("gap input")) && posted.contains(&"gap answer".into()));
    assert!(notices(&o).migration.is_some());
}

#[tokio::test(start_paused = true)]
async fn an_unconfirmed_channel_leaves_notices_to_its_live_owner_and_still_posts_body() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    std::fs::write(&path, b"").unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "unconfirmed-pane");
    let port = Arc::new(Port::default());
    let run = spawn(&o, port.clone());
    settle(&port, 0).await;
    append(&path, &row("legacy-turn", "input under legacy turns"));
    append(&path, &body("legacy-body", "legacy turn answer"));
    settle(&port, 1).await;
    finish(run).await;
    assert_eq!(*port.posts.lock().unwrap(), ["legacy turn answer"]);
    let state = notices(&o);
    assert!(state.migration.is_none() && state.evidence.is_empty());
}

async fn pending_in_frozen_cohort(withdrawn: bool) {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    let prompt = "frozen pending input".to_string();
    let raw = row("frozen", &prompt);
    std::fs::write(&path, b"").unwrap();
    let logical = "frozen-pending-pane";
    let (o, _binding) = begin(runtime.path(), &path, logical);
    let (registry, keys) =
        ambiguous_registration(&path, logical, "73320000000000000000000000000095", &prompt);
    append(&path, &raw);
    let port = Arc::new(Port::default());
    port.messages.lock().unwrap().push(SeenMessage {
        id: 11,
        author_id: 42,
        content: notice(&prompt),
    });
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    actor
        .writer_mut_for_test()
        .record_for_test(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::MigrationStarted {
                snapshot: MigrationSnapshot {
                    sources: vec![MigrationSource {
                        source: source_of(&path),
                        lower: 0,
                        upper: raw.len() as u64,
                        prefix_hash: hex::encode(Sha256::digest(b"")),
                    }],
                    binding_checkpoint: 1,
                    history: MigrationHistory::Fixed {
                        lower: 10,
                        upper: 11,
                    },
                },
            }),
        })
        .unwrap();
    resume(&mut actor);
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    let key = input_key("frozen");
    assert_eq!(notice_evidence(&mut actor, &key), 1);
    assert_eq!(actor.notice_debt_extra_for_test(), 1);
    assert!(
        actor
            .writer_mut_for_test()
            .store()
            .ledger()
            .input_notices()
            .unresolved
            .is_empty(),
        "undecided ownership is not a permanent migration verdict"
    );
    if withdrawn {
        ambiguous_withdraw(&registry, &keys, &prompt);
    } else {
        abandon_rival(&registry, &keys, &prompt);
        ambiguous_receipt(&registry, &keys[0], &path, "frozen", &prompt);
    }
    actor.prepare_notices_for_test(&[]).await;
    let progress = crate::services::tui_o::writer::progress::Publisher::new(CHANNEL);
    actor.deliver_owed_for_test(&progress).await;
    let state = actor.writer_mut_for_test().store().ledger().input_notices();
    assert!(state.imported.is_empty());
    if withdrawn {
        assert_eq!(
            state
                .unresolved
                .values()
                .map(|debt| debt.candidates.clone())
                .collect::<Vec<_>>(),
            [vec![11]],
            "a withdrawn registration takes the ordinary legacy judgment"
        );
        assert_eq!(actor.notice_debt_extra_for_test(), 1);
    } else {
        assert!(state.unresolved.is_empty());
        assert_eq!(
            actor.writer_mut_for_test().store().ledger().excluded(&key),
            Some("input_notice_source")
        );
        assert_eq!(actor.notice_debt_extra_for_test(), 0);
    }
    assert!(port.posts.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn ambiguous_frozen_ownership_is_excluded_only_after_rival_abandoned_and_exact_receipt() {
    pending_in_frozen_cohort(false).await;
}

#[tokio::test(start_paused = true)]
async fn abandoned_ambiguous_frozen_ownership_takes_ordinary_legacy_judgment() {
    pending_in_frozen_cohort(true).await;
}

/// A native input row written at `at`, as Claude stamps each transcript row.
fn stamped(id: &str, prompt: &str, at: chrono::DateTime<chrono::Utc>) -> Vec<u8> {
    let mut b = serde_json::to_vec(&serde_json::json!({
        "type":"user","uuid":id,"timestamp":at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "message":{"role":"user","content":prompt}
    }))
    .unwrap();
    b.push(b'\n');
    b
}

fn past() -> chrono::DateTime<chrono::Utc> {
    "2026-10-19T06:57:08.000Z".parse().unwrap()
}

/// After the deploy, past the instant the writer froze its cohort.
fn later() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() + chrono::TimeDelta::seconds(1)
}

/// Records what the hook proposes for `path` in `logical`: a Pending until its file exists.
fn propose(path: &std::path::Path, logical: &str, cause: p5::BindingCause) {
    let proposal = p5::Proposal {
        channel_id: CHANNEL,
        provider: "claude",
        tmux_session: logical,
        session_id: Some("native"),
        path: path.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Hook(cause),
        hook: None,
    };
    assert_eq!(
        p5::record_source(&proposal).unwrap(),
        p5::Committed::Appended
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Return {
    Regrow,
    Resume,
}

/// The old build follows a new transcript and retires the drained one, keeping its spool; with
/// `released`, the released build already froze a cohort that left the retired source out.
async fn retired_before_the_deploy(released: bool, back: Return) {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    let old = [
        stamped(
            "old",
            "[User: ann (ID: 1111111111111111101)] old discord input",
            past(),
        ),
        body("old-body", "old answer"),
    ];
    let first_row: serde_json::Value = serde_json::from_slice(&old[0]).unwrap();
    assert!(
        first_row["message"]["content"].as_str()
            == Some("[User: ann (ID: 1111111111111111101)] old discord input"),
        "the retired transcript must start with the synthetic Discord input"
    );
    std::fs::write(&path, old.concat()).unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "retired-pane");
    let port = Arc::new(Port::default());
    old_build(&o, &port).await;
    let next = runtime.path().join("next.jsonl");
    std::fs::write(&next, b"").unwrap();
    let _next_binding = bind(
        runtime.path(),
        CHANNEL,
        &source_of(&next),
        "retired-pane-next",
        "73320000000000000000000000000097",
    );
    let mut actor = host(&o, port.clone(), Alarms::default(), u64::MAX);
    *actor.deriver_mut_for_test() = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    resume(&mut actor);
    actor.read_sources_for_test();
    (actor.writer_mut_for_test().store())
        .set_retired(&source_of(&path), true)
        .unwrap();
    if released {
        let snapshot = MigrationSnapshot {
            sources: vec![MigrationSource {
                source: source_of(&next),
                lower: 0,
                upper: 0,
                prefix_hash: hex::encode(Sha256::digest(b"")),
            }],
            binding_checkpoint: 2,
            history: MigrationHistory::Fixed {
                lower: 10,
                upper: 10,
            },
        };
        let entry = Box::new(NoticeEntry::MigrationStarted { snapshot });
        actor
            .writer_mut_for_test()
            .record_for_test(LedgerEntry::InputNotice { entry })
            .unwrap();
    }
    drop(actor);

    let _confirmed = TestConfirmation::new(CHANNEL);
    let run = spawn(&o, port.clone());
    settle(&port, 1).await;
    append(
        &next,
        &stamped("after", "terminal input after the deploy", later()),
    );
    settle(&port, 2).await;
    if back == Return::Resume {
        propose(&path, "retired-pane-next", p5::BindingCause::Resume);
    }
    append(
        &path,
        &stamped("back", "input on the transcript taken up again", later()),
    );
    settle(&port, 3).await;
    finish(run).await;
    let expected = [
        "old answer".to_string(),
        notice("terminal input after the deploy"),
        notice("input on the transcript taken up again"),
    ];
    assert_eq!(
        *port.posts.lock().unwrap(),
        expected,
        "a retired source's retained input is not announced again"
    );

    let again = spawn(&o, port.clone());
    settle(&port, expected.len() + 1).await;
    finish(again).await;
    assert_eq!(
        *port.posts.lock().unwrap(),
        expected,
        "a restart posts nothing"
    );
}

#[tokio::test(start_paused = true)]
async fn a_source_the_old_build_retired_never_backfills_its_retained_inputs_as_notices() {
    retired_before_the_deploy(false, Return::Regrow).await;
}

#[tokio::test(start_paused = true)]
async fn a_cohort_the_released_build_froze_without_a_retired_source_still_floors_it() {
    retired_before_the_deploy(true, Return::Regrow).await;
}

#[tokio::test(start_paused = true)]
async fn a_source_the_released_build_left_out_announces_new_input_after_a_resume() {
    retired_before_the_deploy(true, Return::Resume).await;
}

#[tokio::test(start_paused = true)]
async fn a_source_pending_at_the_freeze_and_resolved_after_it_announces_its_input() {
    let _turns = TURNS.lock().await;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("native.jsonl");
    std::fs::write(
        &path,
        [row("old", "old input"), body("old-body", "old answer")].concat(),
    )
    .unwrap();
    let (o, _binding) = begin(runtime.path(), &path, "pending-pane");
    let port = Arc::new(Port::default());
    legacy(&port, "old input");
    old_build(&o, &port).await;
    // The hook binds the next transcript before Claude has written it.
    let next = runtime.path().join("next.jsonl");
    propose(&next, "pending-pane", p5::BindingCause::Clear);

    let _confirmed = TestConfirmation::new(CHANNEL);
    let run = spawn(&o, port.clone());
    settle(&port, 1).await;
    assert!(
        notices(&o).migration.is_some(),
        "the freeze precedes the resolution"
    );
    std::fs::write(
        &next,
        stamped("first", "first input on the resolved transcript", later()),
    )
    .unwrap();
    propose(&next, "pending-pane", p5::BindingCause::Clear);
    settle(&port, 2).await;
    finish(run).await;
    let expected = [
        "old answer".to_string(),
        notice("first input on the resolved transcript"),
    ];
    assert_eq!(*port.posts.lock().unwrap(), expected);
    let again = spawn(&o, port.clone());
    settle(&port, 3).await;
    finish(again).await;
    assert_eq!(
        *port.posts.lock().unwrap(),
        expected,
        "a restart posts nothing"
    );
}
