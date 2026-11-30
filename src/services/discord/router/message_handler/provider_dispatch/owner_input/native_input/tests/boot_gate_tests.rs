//! The boot gate over an earlier process's unproven record: only an ended execution lets a machine
//! start go, and the record stays as it was.
use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{self as rows, HostedState};
use crate::services::discord::herdr_terminate::{ExecutionEnd, execution_end};
use crate::services::discord::recovery_engine::host_reconcile::{HostReconcile, reconcile_hosted};
use crate::services::session_host::herdr_socket_rig_tests as herdr;
use crate::services::session_host::model::{HostPresence, HostSessionRef};
use crate::services::session_host::test_support::InjectedPresenceGuard;
use crate::services::session_host::{HerdrExecutionMatch as Read, HerdrMismatch, HerdrUnknown};
use crate::services::tui_input::human_frame::history::v2::native;
use HostPresence::{Missing, Present, ProbeFailed};

const MATCH: Row = Row::Bound(Read::Match);
const REPLACED: Row = Row::Bound(Read::Mismatch(HerdrMismatch::ProviderReplaced));
const UNMARKED: Row = Row::Bound(Read::Unknown(HerdrUnknown::MarkerLost));

/// The channel's row, against the orphan's execution.
#[derive(PartialEq)]
enum Row {
    Absent,
    /// No hosted record and no archive.
    Legacy,
    /// No hosted record; the archive holds an ended execution of this owner and nonce.
    Returned {
        same_owner: bool,
        same_nonce: bool,
    },
    Pending,
    /// Its pane reads as this.
    Bound(Read),
    /// Bound and its pane is gone; what the stored provider's process read says.
    Gone(ExecutionEnd),
    Retired,
    Superseded,
    Unreadable,
}

/// The unproven records an earlier process left on one channel.
struct Orphan {
    channel: u64,
    nonce: String,
    owner: String,
    token: String,
    history: Registry,
    records: Vec<(String, native::Ticket)>,
    rig: herdr::HerdrRig,
    pool: sqlx::PgPool,
}

impl Orphan {
    fn new(root: &std::path::Path, channel: u64, pool: &sqlx::PgPool) -> Self {
        let make = crate::services::discord::make_shared_data_for_tests_with_storage;
        Self {
            channel,
            nonce: format!("{channel:032x}"),
            owner: format!("AgentDesk-claude-orphan-{channel}"),
            token: make(None).token_hash.clone(),
            history: Registry::at(root.join("injected_frames.json")),
            records: Vec::new(),
            rig: herdr::HerdrRig::start(),
            pool: pool.clone(),
        }
    }

    /// An attempt `nonce`'s execution on `host` took under `token` and left with no outcome.
    fn leave(&mut self, root: &std::path::Path, (host, token, nonce): (&str, &str, &str)) {
        use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
        let id = self.channel * 10 + self.records.len() as u64;
        let target =
            json!({"host":host,"owner":self.owner,"root":"/orphan","execution_nonce":nonce});
        let warm = root.join(format!("warm-{id}.json"));
        let mut input = Fixture::at_target(warm, id, false, target).input;
        input["identity"] = json!({"primary":id,"queued_generation":1,
            "sources":[{"message_id":id,"queued_generation":1}]});
        let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
        let namespace = format!("claude/{token}");
        self.history.prepare(&namespace, &input).unwrap();
        let ticket = native::Ticket {
            source: Some(self.history.source(&namespace, &key).unwrap()),
            key,
            channel_id: self.channel,
            owning_episode: None,
            extra: Default::default(),
        };
        self.history.prepare_native(&namespace, &ticket).unwrap();
        self.records.push((namespace, ticket));
    }

    fn mark(&self, kind: &str, value: &str) {
        let path = crate::services::tmux_common::session_temp_path(&self.owner, kind);
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(path, value).unwrap();
    }

    fn hosted(&self, owner_name: &str, nonce: &str, state: HostedState) -> serde_json::Value {
        let mut owner = rows::test_support::owner(&self.channel.to_string());
        owner.discord_token_hash.clone_from(&self.token);
        owner.logical_key = owner_name.into();
        owner.owner_node = herdr::NODE.into();
        let mut record = rows::test_support::record(&owner, nonce, state);
        if state != HostedState::Pending {
            record.expected = Some(self.rig.expected(nonce));
            record.location = Some(rows::HostedLocation {
                host: "herdr".into(),
                execution_node: herdr::NODE.into(),
                endpoint_config_key: herdr::KEY.into(),
                socket_addr: self.rig.socket().display().to_string(),
                named_session: herdr::SESSION.into(),
                pane_id: herdr::PANE.into(),
            });
        }
        rows::test_support::wire(&record)
    }

    /// Stores the channel's row as `row`, with the pane and process it stands for.
    async fn seed(&self, row: &Row) {
        let own = |state| Some(self.hosted(&self.owner, &self.nonce, state));
        let (hosted, returned) = match row {
            Row::Absent => return,
            Row::Legacy => (None, None),
            Row::Returned {
                same_owner,
                same_nonce,
            } => {
                let owner = if *same_owner {
                    self.owner.as_str()
                } else {
                    "other"
                };
                let nonce = if *same_nonce {
                    self.nonce.as_str()
                } else {
                    "other"
                };
                (None, Some(self.hosted(owner, nonce, HostedState::Retired)))
            }
            Row::Pending => (own(HostedState::Pending), None),
            Row::Bound(_) | Row::Gone(_) => (own(HostedState::Bound), None),
            Row::Retired => (own(HostedState::Retired), None),
            Row::Superseded => {
                let next = self.hosted(&self.owner, "other", HostedState::Bound);
                (Some(next), None)
            }
            Row::Unreadable => (Some(json!({"schema":2})), None),
        };
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
                 channel_id, hosted_execution, returned_hosted_execution, status)
             VALUES ($1, 'claude', 'discord_channel', $2, $3, $4, $5, 'disconnected')
             ON CONFLICT (session_key) DO UPDATE SET hosted_execution = EXCLUDED.hosted_execution,
                 returned_hosted_execution = EXCLUDED.returned_hosted_execution",
        )
        .bind(format!("claude/{}/test-node:{}", self.token, self.owner))
        .bind(&self.token)
        .bind(self.channel.to_string())
        .bind(&hosted)
        .bind(&returned)
        .execute(&self.pool)
        .await
        .unwrap();
        let reads = match row {
            Row::Bound(read) => HostReconcile::Herdr(*read),
            Row::Gone(_) => HostReconcile::Missing,
            Row::Retired => {
                self.rig.show_panes(&[]);
                self.rig.exists(herdr::PROVIDER, false);
                return;
            }
            _ => return,
        };
        // Only a process read that answers needs the fake OS; without one it cannot be read.
        if *row != Row::Gone(ExecutionEnd::Unconfirmed) {
            let context = self.rig.context(&self.nonce);
            self.rig.run_provider(&context, *row == REPLACED);
            let alive = *row != Row::Gone(ExecutionEnd::Ended);
            self.rig.exists(herdr::PROVIDER, alive);
        }
        self.rig.foreground(&[herdr::PROVIDER]);
        let gone = reads == HostReconcile::Missing;
        self.rig.show_panes(if gone { &[] } else { &[herdr::PANE] });
        if *row != UNMARKED {
            self.mark("host_kind", "herdr");
        }
        let record = serde_json::from_value(hosted.unwrap()).unwrap();
        let reader = crate::services::session_host::SocketHerdrReader::of(&record).unwrap();
        assert_eq!(reconcile_hosted(&self.lookup().await, &reader), reads);
        if let Row::Gone(end) = row {
            let target = crate::services::session_host::herdr_endpoints().target(&record);
            assert_eq!(execution_end(target.unwrap(), record).await, *end);
        }
    }

    async fn lookup(&self) -> rows::HostedLookup {
        let identity = CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &self.token,
            channel_id: &self.channel.to_string(),
        };
        let provider = "claude";
        let key = rows::HostedLookupKey::Canonical { provider, identity };
        rows::load_hosted_execution_pg(&self.pool, key).await
    }

    /// Retires the row: a missing pane's by the recovery that takes it for the end, another's by
    /// the CAS alone.
    async fn retire(&self, row: &Row) {
        use crate::services::herdr_launch::retire;
        let rows::HostedLookup::Found(found) = self.lookup().await else {
            panic!("the row is gone");
        };
        if matches!(row, Row::Gone(_)) {
            let done = retire::observed(&self.pool, &found, retire::Scope::Missing).await;
            assert!(done.unwrap().now);
            return;
        }
        let rows::HostedRecord::Known(record) = &found.record else {
            panic!("the row does not read");
        };
        let done = rows::retire_pg(&self.pool, &found, &record.owner, &self.nonce).await;
        assert_eq!(done.unwrap(), rows::HostedCasOutcome::Written);
    }

    /// Runs the bulk cleanup of disconnected rows; how many it removed.
    async fn clean(&self) -> u64 {
        let judged = rows::load_disconnected_cleanup_rows_pg(&self.pool).await;
        let cleaned = rows::delete_disconnected_sessions_pg(&self.pool, &judged.unwrap()).await;
        cleaned.unwrap()
    }

    /// The next process boots on what these records left.
    async fn boot(&self, root: &std::path::Path) -> Shared {
        let make = crate::services::discord::make_shared_data_for_tests_with_storage;
        let mut next = make(Some(self.pool.clone()));
        std::sync::Arc::get_mut(&mut next)
            .unwrap()
            .restart
            .current_generation = 2;
        let plan = native_prepare::BootInputs::prepare_off_worker(root.to_path_buf(), 2);
        plan.await.unwrap().restore(&next).await.unwrap();
        next
    }

    /// Whether a machine start may take its turn (`Wait::Go`); a held one waits for an event. Every
    /// record stays unproven either way.
    async fn starts(&self, shared: &Shared) -> bool {
        use super::super::super::{Wait, start_waits};
        let named = format!("orphan-{}", self.channel);
        let context =
            json!({"origin":"headless","channel_name_hint":named,"synthetic_label":named});
        let wait = start_waits(shared, ChannelId::new(self.channel), &context).await;
        for (namespace, ticket) in &self.records {
            let saved = self.history.native_settlement(namespace, ticket).unwrap();
            assert!(saved.outcome.is_none() && !saved.cleanup_complete);
        }
        match wait {
            Wait::Go => true,
            Wait::Event(_) => false,
            Wait::Watch(cause, _) => panic!("watched its pane: {cause:?}"),
            Wait::Reject(reason) => panic!("rejected: {reason}"),
        }
    }
}

/// Runs `cases` on one database, each against a channel of its own.
async fn on_each(
    first: u64,
    starts: bool,
    cases: &[(&'static str, Row, HostPresence, &'static str)],
) {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let root = guard.path().join("runtime");
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (at, (host, row, presence, marker)) in (0u64..).zip(cases) {
        let mut orphan = Orphan::new(&root, first + at, &pool);
        let (token, nonce) = (orphan.token.clone(), orphan.nonce.clone());
        orphan.leave(&root, (*host, token.as_str(), nonce.as_str()));
        let _registry = orphan.rig.registry_on_this_thread();
        let session = HostSessionRef::tmux(&orphan.owner);
        let _session = InjectedPresenceGuard::set(session, *presence);
        orphan.seed(row).await;
        match *marker {
            "same" => orphan.mark("spawn_nonce", &nonce),
            "none" => {}
            // An empty marker is one that could not be read.
            other => orphan.mark("spawn_nonce", other),
        }
        let shared = orphan.boot(&root).await;
        assert_eq!(orphan.starts(&shared).await, starts, "case {at} on {host}");
    }
    pool.close().await;
    db.drop().await;
}

/// An earlier execution that ended no longer holds its channel's machine start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ended_executions_unsettled_record_lets_the_machine_start_go_pg() {
    let returned = Row::Returned {
        same_owner: true,
        same_nonce: true,
    };
    let cases = [
        ("tmux", Row::Legacy, Missing, "same"),
        ("tmux", Row::Legacy, Present, "other"),
        ("herdr", Row::Retired, Missing, "same"),
        ("herdr", Row::Superseded, Missing, "other"),
        ("herdr", Row::Gone(ExecutionEnd::Ended), Missing, "same"),
        ("herdr", returned, Present, "other"),
        ("herdr", Row::Absent, Missing, "none"),
        ("herdr", Row::Absent, Missing, "other"),
        ("tmux", Row::Absent, Missing, "none"),
    ];
    on_each(850_001, true, &cases).await;
}

/// An execution that runs, or that the row, the pane, its process, the session or the nonce cannot
/// rule out, holds the start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_or_unread_executions_unsettled_record_holds_the_machine_start_pg() {
    let returned = |same_owner, same_nonce| Row::Returned {
        same_owner,
        same_nonce,
    };
    let alive = Row::Gone(ExecutionEnd::ProviderAlive);
    let unread = Row::Gone(ExecutionEnd::Unconfirmed);
    let cases = [
        ("tmux", Row::Legacy, Present, "same"),
        ("tmux", Row::Legacy, Present, "none"),
        ("tmux", Row::Legacy, ProbeFailed, "other"),
        ("herdr", MATCH, Missing, "same"),
        ("herdr", MATCH, Missing, "other"),
        ("herdr", REPLACED, Missing, "same"),
        ("herdr", UNMARKED, Missing, "same"),
        ("herdr", alive, Missing, "same"),
        ("herdr", unread, Missing, "same"),
        ("herdr", Row::Pending, Missing, "same"),
        ("herdr", Row::Unreadable, Missing, "other"),
        ("herdr", Row::Legacy, Missing, "other"),
        ("herdr", returned(true, false), Missing, "other"),
        ("herdr", returned(false, true), Missing, "other"),
        ("herdr", Row::Absent, ProbeFailed, "none"),
        ("herdr", Row::Absent, Present, "other"),
        ("herdr", Row::Absent, Missing, "same"),
        ("herdr", Row::Absent, Missing, ""),
    ];
    on_each(850_021, false, &cases).await;
}

/// Every unsettled record of this runtime must have ended, read again at each start: a retirement
/// after boot frees the next one, and another runtime's record still holds its channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_execution_retired_after_boot_frees_the_next_machine_start_pg() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let root = guard.path().join("runtime");
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut orphan = Orphan::new(&root, 850_051, &pool);
    let (token, nonce) = (orphan.token.clone(), orphan.nonce.clone());
    orphan.leave(&root, ("herdr", token.as_str(), nonce.as_str()));
    orphan.leave(&root, ("herdr", token.as_str(), "superseded"));
    let mut foreign = Orphan::new(&root, 850_052, &pool);
    foreign.leave(
        &root,
        ("herdr", token.as_str(), foreign.nonce.clone().as_str()),
    );
    foreign.leave(
        &root,
        ("herdr", "another-token", foreign.nonce.clone().as_str()),
    );
    let presence =
        |orphan: &Orphan| InjectedPresenceGuard::set(HostSessionRef::tmux(&orphan.owner), Missing);
    let _sessions = (presence(&orphan), presence(&foreign));
    let _registry = orphan.rig.registry_on_this_thread();
    orphan.seed(&MATCH).await;
    orphan.mark("spawn_nonce", &nonce);
    foreign.seed(&Row::Retired).await;
    let shared = orphan.boot(&root).await;
    assert!(!orphan.starts(&shared).await, "one live execution holds it");
    orphan.seed(&Row::Retired).await;
    assert!(orphan.starts(&shared).await, "its retirement frees it");
    let _registry = foreign.rig.registry_on_this_thread();
    assert!(!foreign.starts(&shared).await, "another runtime's record");
    pool.close().await;
    db.drop().await;
}

/// A missing row is an ended execution's because ordinary cleanup keeps a live one's: only the
/// retired row goes, and the channel it freed stays free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cleanup_removes_only_an_ended_executions_row_and_its_channel_stays_free_pg() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let root = guard.path().join("runtime");
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut orphan = Orphan::new(&root, 850_061, &pool);
    let (token, nonce) = (orphan.token.clone(), orphan.nonce.clone());
    orphan.leave(&root, ("herdr", token.as_str(), nonce.as_str()));
    let _registry = orphan.rig.registry_on_this_thread();
    let session = HostSessionRef::tmux(&orphan.owner);
    let _session = InjectedPresenceGuard::set(session, Missing);
    let shared = orphan.boot(&root).await;
    for (row, deleted) in [(Row::Pending, 0), (MATCH, 0), (Row::Retired, 1)] {
        orphan.seed(&row).await;
        assert_eq!(orphan.starts(&shared).await, deleted == 1);
        let judged = rows::load_disconnected_cleanup_rows_pg(&pool).await;
        let cleaned = rows::delete_disconnected_sessions_pg(&pool, &judged.unwrap()).await;
        assert_eq!(cleaned, Ok(deleted));
    }
    assert_eq!(orphan.lookup().await, rows::HostedLookup::Missing);
    assert!(
        orphan.starts(&shared).await,
        "its row's removal holds nothing"
    );
    let shared = orphan.boot(&root).await;
    assert!(orphan.starts(&shared).await, "nor does a later boot");
    pool.close().await;
    db.drop().await;
}

/// A Retired row is an end only while its pane and provider read so again: a recovery retires a
/// missing pane's execution whose provider may live on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retired_execution_lets_the_machine_start_go_only_when_its_end_reads_again_pg() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let root = guard.path().join("runtime");
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let cases = [
        (Row::Gone(ExecutionEnd::ProviderAlive), false),
        (Row::Gone(ExecutionEnd::Unconfirmed), false),
        (MATCH, false),
        (Row::Pending, false),
        (Row::Gone(ExecutionEnd::Ended), true),
    ];
    for (at, (row, starts)) in (0u64..).zip(&cases) {
        let mut orphan = Orphan::new(&root, 850_071 + at, &pool);
        let (token, nonce) = (orphan.token.clone(), orphan.nonce.clone());
        orphan.leave(&root, ("herdr", token.as_str(), nonce.as_str()));
        let _registry = orphan.rig.registry_on_this_thread();
        let session = HostSessionRef::tmux(&orphan.owner);
        let _session = InjectedPresenceGuard::set(session, Missing);
        orphan.seed(row).await;
        orphan.mark("spawn_nonce", &nonce);
        orphan.retire(row).await;
        let shared = orphan.boot(&root).await;
        assert_eq!(orphan.starts(&shared).await, *starts, "case {at}");
    }
    pool.close().await;
    db.drop().await;
}

#[derive(Clone, Default)]
struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut logs = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        logs.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Today's contract, for the change that keeps a deleted row's end evidence to revise: the spawn
/// nonce a normal end leaves holds the channel once its row is deleted, and one line says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_row_with_its_spawn_nonce_stays_held_until_end_evidence_is_kept_pg() {
    let guard = crate::config::TestRuntimeRootGuard::new();
    let root = guard.path().join("runtime");
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _logs = tracing::subscriber::set_default(subscriber);
    let mut orphan = Orphan::new(&root, 850_081, &pool);
    let (token, nonce) = (orphan.token.clone(), orphan.nonce.clone());
    orphan.leave(&root, ("herdr", token.as_str(), nonce.as_str()));
    let _registry = orphan.rig.registry_on_this_thread();
    let session = HostSessionRef::tmux(&orphan.owner);
    let _session = InjectedPresenceGuard::set(session, Missing);
    let ended = Row::Gone(ExecutionEnd::Ended);
    orphan.seed(&ended).await;
    orphan.mark("spawn_nonce", &nonce);
    orphan.retire(&ended).await;
    let shared = orphan.boot(&root).await;
    assert!(orphan.starts(&shared).await, "its retirement frees it");
    assert_eq!(orphan.clean().await, 1);
    assert!(!orphan.starts(&shared).await, "the marker alone holds it");
    let shared = orphan.boot(&root).await;
    assert!(!orphan.starts(&shared).await, "a later boot does too");
    let told = String::from_utf8(logs.0.lock().unwrap_or_else(|e| e.into_inner()).clone());
    let told = told.unwrap().matches("hosted row is gone").count();
    assert_eq!(told, 1);
    let marker = crate::services::tmux_common::session_temp_path(&orphan.owner, "spawn_nonce");
    std::fs::remove_file(marker).unwrap();
    assert!(orphan.starts(&shared).await, "without it the start goes");
    pool.close().await;
    db.drop().await;
}

/// A gate whose unsettled inputs could not be read stays shut; an answer with none opens it.
#[tokio::test]
async fn a_lost_answer_of_the_unsettled_inputs_holds_the_gate() {
    use crate::services::discord::turn_finalizer::actor_state::FinalizeMsg;
    let _root = crate::config::TestRuntimeRootGuard::new();
    for answers in [false, true] {
        let make = crate::services::discord::make_shared_data_for_tests_with_storage;
        let mut shared = make(None);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let finalizer = &mut std::sync::Arc::get_mut(&mut shared).unwrap().turn_finalizer;
        std::sync::Arc::get_mut(finalizer).unwrap().tx = tx;
        tokio::spawn(async move {
            while let Some(message) = rx.recv().await {
                match message {
                    FinalizeMsg::NativeBootReady { ack, .. } => {
                        let _ = ack.send(false);
                    }
                    FinalizeMsg::NativeInputs { ack, .. } if answers => {
                        let _ = ack.send(Default::default());
                    }
                    _ => {}
                }
            }
        });
        let ready = native_prepare::boot_ready(&shared, ChannelId::new(850_091)).await;
        assert_eq!(ready, answers);
    }
}
