use super::*;

use crate::services::tui_o::turn_mode::TestConfirmation;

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
