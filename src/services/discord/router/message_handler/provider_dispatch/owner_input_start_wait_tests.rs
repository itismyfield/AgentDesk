//! How a read start waits: Ready goes on, an unrecoverable execution is settled after claim, and an
//! unrecovered or unclear read is watched by the same observation, which carries what it read.
use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{self as rows, HostedState};
use crate::services::discord::herdr_terminate::{ExecutionEnd, execution_end};
use crate::services::discord::recovery_engine::host_reconcile::{HostReconcile, reconcile_hosted};
use crate::services::discord::turn_finalizer::native_prepare;
use crate::services::session_host::herdr_socket_rig_tests as herdr;
use crate::services::session_host::model::{HostPresence, HostSessionRef};
use crate::services::session_host::test_support::InjectedPresenceGuard;
use crate::services::session_host::{
    self, HerdrExecutionMatch as Read, HerdrMismatch, HerdrUnknown,
};
use crate::services::tui_input::human_frame::history::v2::Registry;
use crate::services::tui_input::human_frame::history::v2::native;
use HostPresence::{Missing, Present};
use serde_json::json;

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
    /// Its pane reads as this.
    Bound(Read),
    /// Bound and its pane is gone; what the stored provider's process read says.
    Gone(ExecutionEnd),
    Retired,
    Superseded,
}

/// The unproven records an earlier process left on one channel.
pub(crate) struct Orphan {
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
        Self::with_host(root, channel, pool, herdr::HerdrRig::start())
    }

    fn with_host(
        root: &std::path::Path,
        channel: u64,
        pool: &sqlx::PgPool,
        rig: herdr::HerdrRig,
    ) -> Self {
        let make = crate::services::discord::make_shared_data_for_tests_with_storage;
        Self {
            channel,
            nonce: format!("{channel:032x}"),
            owner: ProviderKind::Claude.build_tmux_session_name(&format!("orphan-{channel}")),
            token: make(None).token_hash.clone(),
            history: Registry::at(root.join("injected_frames.json")),
            records: Vec::new(),
            rig,
            pool: pool.clone(),
        }
    }

    /// The earlier execution keeps its Bound row and its input stays unsettled: the gate opened on
    /// a read, not on a settlement it wrote.
    async fn assert_unsettled_bound(&self) {
        let rows::HostedLookup::Found(row) = self.lookup().await else {
            panic!("lost earlier row")
        };
        assert!(matches!(row.record, rows::HostedRecord::Known(ref stored)
            if stored.state == HostedState::Bound && stored.execution_nonce == self.nonce));
        let (ns, ticket) = &self.records[0];
        let saved = self.history.native_settlement(ns, ticket).unwrap();
        assert!(saved.outcome.is_none() && !saved.cleanup_complete);
    }

    /// An attempt `nonce`'s execution on `host` took under `token` and left with no outcome.
    fn leave(&mut self, root: &std::path::Path, execution: (&str, &str, &str)) {
        self.leave_at(root, execution, (Some(1), &[Some(1)]));
    }

    /// `leave`, of an input queued at these generations; `None` leaves the field out.
    fn leave_at(
        &mut self,
        root: &std::path::Path,
        (host, token, nonce): (&str, &str, &str),
        (primary, sources): (Option<u64>, &[Option<u64>]),
    ) {
        use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
        let id = self.channel * 10 + self.records.len() as u64;
        let target =
            json!({"host":host,"owner":self.owner,"root":"/orphan","execution_nonce":nonce});
        let warm = root.join(format!("warm-{id}.json"));
        let mut input = Fixture::at_target(warm, id, false, target).input;
        let at = |mut facts: serde_json::Value, generation: Option<u64>| {
            if let Some(generation) = generation {
                facts["queued_generation"] = json!(generation);
            }
            facts
        };
        let sources: Vec<_> = (id..)
            .zip(sources)
            .map(|(id, generation)| at(json!({"message_id":id}), *generation))
            .collect();
        input["identity"] = at(json!({"primary":id,"sources":sources}), primary);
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
        let path = session_host::session_temp_path(&self.owner, kind);
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(path, value).unwrap();
    }

    fn hosted(&self, owner_name: &str, nonce: &str, state: HostedState) -> serde_json::Value {
        let mut owner = rows::test_support::owner(&self.channel.to_string());
        owner.discord_token_hash.clone_from(&self.token);
        owner.logical_key = owner_name.into();
        owner.owner_node = herdr::NODE.into();
        owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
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
            Row::Bound(_) | Row::Gone(_) => (own(HostedState::Bound), None),
            Row::Retired => (own(HostedState::Retired), None),
            Row::Superseded => {
                let next = self.hosted(&self.owner, "other", HostedState::Bound);
                (Some(next), None)
            }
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
        let reader = session_host::SocketHerdrReader::of(&record).unwrap();
        assert_eq!(reconcile_hosted(&self.lookup().await, &reader), reads);
        if let Row::Gone(end) = row {
            let target = session_host::herdr_endpoints().target(&record);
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

    /// Whether the channel's boot gate reads open over these records; every record stays unproven
    /// either way.
    async fn starts(&self, shared: &Shared) -> bool {
        let ready = native_prepare::boot_ready(shared, ChannelId::new(self.channel)).await;
        for (namespace, ticket) in &self.records {
            let saved = self.history.native_settlement(namespace, ticket).unwrap();
            assert!(saved.outcome.is_none() && !saved.cleanup_complete);
        }
        ready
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
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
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

/// An earlier execution that ended no longer holds its channel's boot gate.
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

/// An unsettled input on a live Herdr execution: Herdr reporting its agent between turns opens the
/// boot gate and recovery wakes the drive; a working agent keeps both closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_herdr_pane_between_turns_opens_the_boot_gate_and_recovery_wakes_pg() {
    use crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let guard = crate::config::TestRuntimeRootGuard::new();
    let root = guard.path().join("runtime");
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut orphan = Orphan::new(&root, 850_101, &pool);
    let (token, nonce) = (orphan.token.clone(), orphan.nonce.clone());
    orphan.leave(&root, ("herdr", &token, &nonce));
    let _registry = orphan.rig.registry_on_this_thread();
    let _session = InjectedPresenceGuard::set(HostSessionRef::tmux(&orphan.owner), Present);
    orphan.seed(&MATCH).await;
    orphan.mark("spawn_nonce", &nonce);
    let shared = orphan.boot(&root).await;
    let channel = ChannelId::new(orphan.channel);
    let wakes = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = wakes.clone();
    set_owner_wake_for_tests(
        channel,
        Some(std::sync::Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        })),
    );
    for (status, open) in [("working", false), ("done", true), ("idle", true)] {
        orphan.rig.show_panes_as(&[herdr::PANE], status);
        assert_eq!(orphan.starts(&shared).await, open, "{status}");
        let before = wakes.load(Ordering::SeqCst);
        super::super::recover(&shared, channel).await;
        let woke = wakes.load(Ordering::SeqCst) > before;
        assert_eq!(
            woke, open,
            "{status}: recovery wakes the drive only through an open gate"
        );
    }
    orphan.assert_unsettled_bound().await;
    set_owner_wake_for_tests(channel, None);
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

#[tokio::test(flavor = "current_thread")]
async fn reconnected_start_wait_logs_held_reason_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::host_defer_gate::tests::{map_channel, postgres};
    use crate::services::herdr_launch::o_store_for_test;
    use crate::services::tui_o::{cutover, ownership::OwnershipGate};
    use crate::services::tui_o::{shadow, writer::host};
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use std::sync::Arc;

    let guard = crate::config::TestRuntimeRootGuard::new();
    let root = guard.path().join("runtime");
    let (db, pool) = postgres().await;
    let orphan = Orphan::new(&root, 8_512_001, &pool);
    let channel = ChannelId::new(orphan.channel);
    let name = format!("orphan-{}", orphan.channel);
    let _registry = orphan.rig.registry_on_this_thread();
    let config = serde_json::from_value(json!({
        "server": {},
        "agents": [{"id": "reconnected-start", "name": "Reconnected start", "provider": "claude",
            "channels": {"claude": {"id": orphan.channel.to_string(), "name": name, "runtime": "tui"}}}],
        "cluster": {"instance_id": herdr::NODE},
        "session_hosts": {"herdr": {
            "endpoints": {(herdr::KEY): {"execution_node": herdr::NODE,
                "socket_path": orphan.rig.socket(), "herdr_home": "/adk/herdr",
                "herdr_session": herdr::SESSION}},
            "channels": {(orphan.channel.to_string()): herdr::KEY}
        }}
    }))
    .unwrap();
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    orphan.seed(&MATCH).await;
    orphan.rig.answer(
        "pane.read",
        json!({"type":"pane_read", "read": {
            "pane_id":herdr::PANE, "source":"recent_unwrapped", "text":"❯ ",
            "revision":1, "truncated":false
        }}),
    );
    let shared = orphan.boot(&root).await;
    map_channel(&shared, channel, &name).await;

    let _output = cutover::test_override::force_channels(&[(orphan.channel, ClaudeTui)]);
    o_store_for_test(guard.path(), &[orphan.channel]);
    // The writer's fixture source has no binding to the reconnected execution.
    let path = guard.path().join("writer.jsonl");
    std::fs::write(&path, "").unwrap();
    let source = shadow::binding_reader::source_id_for("writer", &path).unwrap();
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let mut writers = host::start_managed(
        shadow::ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        || host::HostParts {
            io: host::test_io::TestHost::new([(orphan.channel, source)]),
            runtime_root: Some(guard.path().to_path_buf()),
            gate,
            readiness: host::process_readiness(),
        },
    );
    let writer = writers.pop().expect("start the channel writer");
    poll_within(
        async || {
            host::channel_accepts(orphan.channel)
                .then_some(())
                .ok_or_else(|| "writer is not accepting output".into())
        },
        WAIT_CAP,
        "channel writer readiness",
    )
    .await
    .unwrap();

    let logs = Logs::default();
    let output = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || output.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let capture = tracing::subscriber::set_default(subscriber);
    let wait = super::super::start_waits(&shared, channel, &json!({"origin":"headless"})).await;
    drop(capture);
    assert_eq!(wait.cause(), Some(Screen::Unknown));
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let event = logs
        .lines()
        .find(|line| {
            line.contains("INFO ")
                && line.contains("start dead-Bound recovery waits")
                && line.contains("reason=\"retire: ProviderRunning\"")
        })
        .unwrap_or_else(|| panic!("missing ProviderRunning INFO event: {logs}"));

    await_within(writer.stop_and_join(), WAIT_CAP)
        .await
        .unwrap();
    pool.close().await;
    db.drop().await;
    assert!(event.contains("held_reason=\"source_missing\""), "{event}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_codex_start_with_no_turn_boundary_does_not_wait_for_activity_pg() {
    use crate::services::discord::host_defer_gate::tests::{map_channel, postgres};
    use crate::services::discord::turn_presence::activity::{self, Activity, tests};
    use std::sync::Arc;

    let root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    let id = 8_512_002;
    let channel = ChannelId::new(id);
    let name = "codex-unknown";
    let rig = herdr::HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let config = serde_json::from_value(json!({
        "server": {},
        "agents": [{"id": name, "name": name, "provider": "codex",
            "channels": {"codex": {"id": id.to_string(), "name": name, "runtime": "tui"}}}],
        "cluster": {"instance_id": herdr::NODE},
        "session_hosts": {"herdr": {
            "endpoints": {(herdr::KEY): {"execution_node": herdr::NODE,
                "socket_path": rig.socket(), "herdr_home": "/adk/herdr",
                "herdr_session": herdr::SESSION}},
            "channels": {(id.to_string()): herdr::KEY}
        }}
    }))
    .unwrap();
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let provider = ProviderKind::Codex;
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    map_channel(&shared, channel, name).await;
    let _binding = tests::BindingRoot::enter(root.path());
    let path = root.path().join("rollout.jsonl");
    tests::write(
        &path,
        &[json!({"type":"session_meta","payload":{"id":"parent","cwd":root.path()}})],
    );
    let pane = provider.build_tmux_session_name(name);
    let _turn = tests::bind_turn_mode_transcript(&shared, &provider, id, &pane, &path);
    let read = activity::activity_now(&shared, &provider, channel).await;
    assert_eq!(read.activity, Activity::Unknown);
    let wait = super::super::start_waits(&shared, channel, &json!({"origin":"headless"})).await;
    assert!(
        matches!(wait, super::super::Wait::Go),
        "held for {:?}",
        wait.cause()
    );
    pool.close().await;
    db.drop().await;
}
