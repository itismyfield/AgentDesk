use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLocation, HostedOwner, HostedState, test_support::record,
};
use crate::services::discord::turn_presence::activity::{self, Activity};
use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
use crate::services::tui_o::cutover::test_override::isolated_binding_case as isolated;
use crate::services::tui_o::shadow::{UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_prompt_dedupe::binding_events as p5;
use crate::test_support::wait::{WAIT_CAP, await_within, join_within, recv_within};
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

type EventHook = Box<dyn FnMut(&str) + Send>;
type HaltHook = Box<dyn FnOnce() + Send>;

#[derive(Clone, Default)]
pub(super) struct Log(
    Arc<std::sync::Mutex<Vec<u8>>>,
    Arc<std::sync::Mutex<Option<HaltHook>>>,
    Arc<std::sync::Mutex<Option<EventHook>>>,
);
impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if String::from_utf8_lossy(bytes).contains("writer actor stopped")
            && let Some(hook) = self.1.lock().unwrap().take()
        {
            hook();
        }
        self.0.lock().unwrap().extend_from_slice(bytes);
        if let Some(hook) = self.2.lock().unwrap().as_mut() {
            hook(&String::from_utf8_lossy(bytes));
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Log {
    type Writer = Self;
    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}
impl Log {
    #[cfg(unix)]
    pub(super) fn on_step(&self, hook: impl FnMut(&str) + Send + 'static) {
        *self.2.lock().unwrap() = Some(Box::new(hook));
    }

    pub(super) fn count(&self, text: &str) -> usize {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .matches(text)
            .count()
    }
}

struct PgOutage {
    command: std::sync::mpsc::Sender<Option<bool>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl PgOutage {
    fn install(pool: &sqlx::PgPool, stage: Arc<AtomicUsize>) -> (Self, EventHook) {
        let options = pool.connect_options();
        let (command, commands) = std::sync::mpsc::channel();
        let (acknowledge, acknowledgements) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            use sqlx::Connection;
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let mut connection = sqlx::PgConnection::connect_with(&options).await.unwrap();
                    let mut hidden = false;
                    while let Some(hide) = recv_within(&commands, WAIT_CAP) {
                        let query = if hide {
                            "ALTER TABLE sessions RENAME TO sessions_retry_outage"
                        } else {
                            "ALTER TABLE sessions_retry_outage RENAME TO sessions"
                        };
                        sqlx::query(query).execute(&mut connection).await.unwrap();
                        hidden = hide;
                        acknowledge.send(()).unwrap();
                    }
                    if hidden {
                        sqlx::query("ALTER TABLE sessions_retry_outage RENAME TO sessions")
                            .execute(&mut connection)
                            .await
                            .unwrap();
                    }
                });
        });
        let sender = command.clone();
        let (mut hidden, mut restored) = (false, false);
        let hook: EventHook = Box::new(move |text| {
            if !hidden && text.contains("missing-source evidence changed; recovering") {
                sender.send(Some(true)).unwrap();
                acknowledgements
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
                hidden = true;
            } else if hidden
                && !restored
                && (text.contains("missing-source retry awaits readable metadata")
                    || text.contains("stage=\"hosted\" status=\"start\""))
            {
                stage.store(
                    if text.contains("awaits readable metadata") {
                        1
                    } else {
                        2
                    },
                    AtomicOrdering::SeqCst,
                );
                sender.send(Some(false)).unwrap();
                acknowledgements
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
                restored = true;
            }
        });
        (
            Self {
                command,
                thread: Some(thread),
            },
            hook,
        )
    }
    fn finish(mut self) {
        self.command.send(None).unwrap();
        join_within(self.thread.take().unwrap(), WAIT_CAP);
    }
}
impl Drop for PgOutage {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.command.send(None);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                join_within(thread, WAIT_CAP)
            }));
        }
    }
}

#[track_caller]
pub(super) fn until(mut predicate: impl FnMut() -> bool) -> impl std::future::Future<Output = ()> {
    let at = std::panic::Location::caller();
    async move {
        tokio::time::timeout(Duration::from_secs(20), async {
            while !predicate() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|error| {
            panic!("{at}: production writer must reach the requested state: {error:?}")
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    Source,
    Presence,
    Binding,
    ReplayedBinding,
    InterruptedPresence,
    EarlySource,
    RuntimeSource,
    AbsentBoundRuntime,
    HeldNewSource,
    ClaudeFresh,
    ClaudeFreshAfterClear,
    ClaudeFailedPending,
    ClaudeFailedBeforeAttach,
    ClaudeRenumbered,
    ClaudeFollowedBeforeMissing,
    ClaudeTmuxMissing,
    ClaudeUnknownPost,
    ClaudeDormant,
    ClaudeDormantAtBoot,
    ClaudeDormantUnknownPost,
    Stop,
    Retire,
    Replaced,
    AlternatingReasons,
}

pub(super) fn transcript(root: &Path, name: &str) -> SourceId {
    let path = root.join(name);
    std::fs::write(&path, b"{}\n").unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    crate::services::tui_o::shadow::binding_reader::source_id_for(&session, &path).unwrap()
}

pub(super) fn bind(
    root: &Path,
    channel: u64,
    pane: &str,
    seq: u64,
    old: Option<&SourceId>,
    new: &SourceId,
) {
    let event = binding_event(
        channel,
        pane,
        seq,
        old,
        p5::BindingTarget::Source(new.clone()),
    );
    append_event(root, &event, false);
}

fn binding_event(
    channel: u64,
    pane: &str,
    seq: u64,
    old: Option<&SourceId>,
    new: p5::BindingTarget,
) -> p5::BindingEvent {
    let now = chrono::Utc::now();
    p5::BindingEvent {
        seq,
        channel_id: channel,
        provider: "claude".into(),
        tmux_session: pane.into(),
        execution_nonce: Some("bound-incarnation".into()),
        old: old.cloned(),
        new,
        cause: p5::BindingCause::Clear,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: Some("SessionStart".into()),
            received_at: now,
        },
        committed_at: now,
    }
}

fn append_event(root: &Path, event: &p5::BindingEvent, verified: bool) {
    let channel = event.channel_id;
    let dir = root.join(p5::BINDING_EVENTS_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{channel}.log")))
        .unwrap();
    let mut row = serde_json::to_value(event).unwrap();
    if verified {
        row["verified"] = true.into();
    }
    writeln!(log, "{row}").unwrap();
    log.sync_all().unwrap();
    p5::forget_channel_for_tests(channel);
}

fn stat_claude_start(
    root: &Path,
    channel: u64,
    pane: &str,
    contents: Option<&str>,
) -> (String, PathBuf, String) {
    let (native, path, nonce) = prepare_claude_start(root, channel, pane);
    if let Some(text) = contents {
        write_claude_reply(&path, &native, text);
    }
    crate::services::tui_prompt_dedupe::register_tmux_channel(pane, channel);
    register_claude_stat(pane, &path, &native);
    (native, path, nonce)
}

pub(super) fn prepare_claude_start(
    root: &Path,
    channel: u64,
    pane: &str,
) -> (String, PathBuf, String) {
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };
    let native = uuid::Uuid::new_v4().to_string();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let project = root.join("projects/fixture");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{native}.jsonl"));
    let context = PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: pane.into(),
        channel_id: Some(channel),
        owner_runtime_root: crate::services::session_host::current_tmux_owner_marker(),
        host: None,
        expected_native_session_id: Some(native.clone()),
        launch_mode: "fresh".into(),
        provider_root: Some(root.join("projects")),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    crate::services::tmux_common::spawn_markers::stamp_spawn_markers(pane, Some(&context)).unwrap();
    (native, path, nonce)
}

fn register_claude_stat(pane: &str, path: &Path, native: &str) {
    use crate::services::tui_prompt_dedupe::{
        TuiRuntimeBinding, register_launched_tmux_runtime_binding_under_source_authority,
    };
    let binding = TuiRuntimeBinding {
        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        output_path: path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(native.into()),
        last_offset: 0,
        relay_last_offset: None,
    };
    assert!(crate::services::session_host::with_tmux_source_authority(
        pane,
        |authority| register_launched_tmux_runtime_binding_under_source_authority(
            authority, binding
        )
    ));
}

fn write_claude_reply(path: &Path, native: &str, text: &str) {
    let rows = [
        json!({"type":"user","uuid":"fresh-input","sessionId":native,
            "message":{"role":"user","content":"new input"}}),
        json!({"type":"assistant","uuid":"fresh-answer","sessionId":native,"apiBlockIndex":0,
            "message":{"id":"fresh-answer","content":[{"type":"text","text":text}]}}),
    ];
    std::fs::write(
        path,
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>(),
    )
    .unwrap();
}

async fn expect_missing_route(channel: u64, open: bool) {
    let placement = intake_route::for_input_placement("claude", channel).await;
    let claimed = intake_route::for_claimed_input("claude", channel, 1, "claimed").await;
    for route in [placement, claimed] {
        if open {
            assert_eq!(route, IntakeRoute::Gateway);
        } else {
            assert!(matches!(route, IntakeRoute::Hold(_)), "{route:?}");
        }
    }
    assert_eq!(
        intake_route::held_input_channels("claude")
            .await
            .unwrap()
            .contains(&channel.to_string()),
        !open
    );
}

async fn scenario(role: &str, wake: Wake) {
    let source_returns = !matches!(wake, Wake::Presence | Wake::InterruptedPresence);
    let root = crate::config::TestRuntimeRootGuard::new();
    let _binding = activity::tests::BindingRoot::enter(root.path());
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let _namespace = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "TMUX_TMPDIR",
        &root.path().canonicalize().unwrap(),
    );
    let _pane = crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("TMUX");
    let channel = 78_780_000 + u64::from(role == "worker") * 10 + u64::from(source_returns);
    let name = format!("missing-halt-{channel}");
    let pane = ProviderKind::Claude.build_tmux_session_name(&name);
    let tmux_only = wake == Wake::ClaudeTmuxMissing;
    let hosts = [(channel, "mac-a")];
    crate::config::session_hosts::install_for_test(
        Some("mac-a"),
        if tmux_only { &[] } else { &hosts },
    );
    let config: crate::config::Config = serde_json::from_value(json!({"server":{},
        "cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
        "agents":[{"id":"missing-agent","name":"fixture","provider":"claude",
            "channels":{"claude":{"id":channel.to_string(),"name":name,"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[channel],"dormant_channels": if role == "worker" { vec![channel] } else { vec![] }}}})).unwrap();
    crate::config_live_reload::install(config.clone());
    let _selected = cutover::test_override::force_boot(
        BootChannels::validate(&config)
            .unwrap()
            .adopted(Adoption::Committed),
    );
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(channel);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .unwrap();
    eprintln!("MISSING_HALT_PG_REAL database={database} role={role} wake={wake:?}");
    if role == "worker" {
        execution::tests::admission(&pool, "claude", channel, "mac-a").await;
        let permit = execution::read(&pool, "claude", channel, "mac-a")
            .await
            .unwrap()
            .unwrap();
        cutover::boot_snapshot()
            .unwrap()
            .install_execution(channel, Some(Ok(permit)));
    }
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, channel, role).await;
    #[cfg(unix)]
    native_boot(&shared);
    crate::services::discord::host_defer_gate::tests::map_channel(
        &shared,
        serenity::ChannelId::new(channel),
        &name,
    )
    .await;
    let discord = Discord::new().await;
    let server = gateway_context(&shared, channel).await;
    let _rest = crate::services::discord::shared_state::test_rest::install(discord.http.clone());
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: shared.token_hash.clone(),
        channel_id: channel.to_string(),
        logical_key: pane.clone(),
        owner_node: "mac-a".into(),
        runtime_root: root.path().display().to_string(),
    };
    let dormant = matches!(
        wake,
        Wake::ClaudeDormant | Wake::ClaudeDormantAtBoot | Wake::ClaudeDormantUnknownPost
    );
    let mut row = record(
        &owner,
        if dormant {
            "bound-incarnation"
        } else {
            "orphan-execution"
        },
        HostedState::Pending,
    );
    let absent = dormant || wake == Wake::AbsentBoundRuntime;
    if absent {
        row.state = HostedState::Retired;
        let endpoint = crate::config::session_hosts::core_endpoint(channel).unwrap();
        row.location = Some(HostedLocation {
            host: "herdr_core".into(),
            execution_node: endpoint.execution_node,
            endpoint_config_key: endpoint.key,
            socket_addr: endpoint.socket_path.display().to_string(),
            named_session: crate::domain::provider::naming::build_hosted_session_name(channel),
            pane_id: "orphan-pane".into(),
        });
    }
    let key = crate::services::discord::adk_session::build_namespaced_session_key(
        &shared.token_hash,
        &ProviderKind::Claude,
        &pane,
    );
    crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_hashed(
        &pool,
        &key,
        channel,
        &shared.token_hash,
        Some(serde_json::to_value(&row).unwrap()),
    )
    .await;
    if !tmux_only {
        let reading = activity::reading_now(
            &shared,
            &ProviderKind::Claude,
            serenity::ChannelId::new(channel),
        )
        .await;
        assert_eq!(
            reading.observed.activity,
            if absent {
                Activity::Idle
            } else {
                Activity::Unknown
            }
        );
        assert!(reading.publish_if_current(|| ()).await.is_some());
    }
    let saved = root.path().join("source-kept");
    let (store, era, source) = missing_store_with(root.path(), channel, None, |path| {
        std::fs::hard_link(path, &saved).unwrap();
    });
    crate::services::tui_o::channel_policy::install(&config).unwrap();
    let clear_first = wake == Wake::ClaudeFreshAfterClear;
    let followed_first = wake == Wake::ClaudeFollowedBeforeMissing;
    let before_attach = wake == Wake::ClaudeFailedBeforeAttach;
    let renumbered = wake == Wake::ClaudeRenumbered;
    let fresh = dormant
        || matches!(
            wake,
            Wake::ClaudeFresh
                | Wake::ClaudeFreshAfterClear
                | Wake::ClaudeFailedPending
                | Wake::ClaudeFailedBeforeAttach
                | Wake::ClaudeRenumbered
                | Wake::ClaudeFollowedBeforeMissing
                | Wake::ClaudeTmuxMissing
                | Wake::ClaudeUnknownPost
        );
    let fresh_allowed = fresh
        && !matches!(
            wake,
            Wake::ClaudeUnknownPost | Wake::ClaudeDormantUnknownPost
        );
    let reply = "fresh Claude reply after pinned transcript deletion";
    let mut pinned = source.clone();
    let mut bound_nonce = "bound-incarnation".to_owned();
    if fresh {
        let mut bound = binding_event(
            channel,
            &pane,
            1,
            None,
            p5::BindingTarget::Source(source.clone()),
        );
        if before_attach {
            bound_nonce = prepare_claude_start(root.path(), channel, &pane).2;
            bound.execution_nonce = Some(bound_nonce.clone());
        }
        append_event(root.path(), &bound, true);
        if renumbered {
            pinned.dev ^= 1;
            bound_nonce = prepare_claude_start(root.path(), channel, &pane).2;
            let mut repin = binding_event(
                channel,
                &pane,
                2,
                Some(&source),
                p5::BindingTarget::Source(pinned.clone()),
            );
            repin.execution_nonce = Some(bound_nonce.clone());
            repin.cause = p5::BindingCause::Resume;
            append_event(root.path(), &repin, true);
            assert_eq!(
                p5::pinned_source(channel, &pane).unwrap(),
                Some(pinned.clone())
            );
        }
        let mut initial = store.open_channel(&era, channel).unwrap().unwrap();
        if followed_first || renumbered || dormant {
            initial
                .set_binding_checkpoint(if renumbered { 2 } else { 1 })
                .unwrap();
        }
        let anchor_id = initial.ledger().anchor();
        initial
            .append_ledger(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                serial: 0,
                unit_key: UnitKey {
                    channel_id: channel,
                    provider: ShadowProvider::Claude,
                    native_key: "missing-old-answer".into(),
                    kind: UnitKind::Body,
                },
                piece_index: 0,
                payload: "old answer".into(),
                anchor_id,
                epoch: 1,
                reply_to: None,
                notice_origin: None,
                nonce: None,
                local_retry: None,
            })
            .unwrap();
        if fresh_allowed {
            initial
                .append_ledger(LedgerEntry::Posted {
                    serial: 0,
                    msg_id: 9000,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                })
                .unwrap();
        }
        drop(initial);
        let reopened = store.open_channel(&era, channel).unwrap().unwrap();
        let ledger = reopened.ledger();
        assert_eq!(
            ledger.violation(),
            None,
            "invalid old output fixture for {wake:?}"
        );
        assert_eq!(
            ledger.piece(0).unwrap().outcome,
            fresh_allowed.then_some(PieceOutcome::Posted(9000))
        );
        assert_eq!(
            ledger.unresolved().map(|(serial, _)| serial),
            (!fresh_allowed).then_some(0)
        );
    }
    let mut original = retained_bytes(root.path(), channel, &source);
    let log = Log::default();
    let outage_stage = Arc::new(AtomicUsize::new(0));
    let mut outage = None;
    if wake == Wake::InterruptedPresence {
        let (guard, hook) = PgOutage::install(&pool, outage_stage.clone());
        *log.2.lock().unwrap() = Some(hook);
        outage = Some(guard);
    }
    if wake == Wake::ReplayedBinding {
        let path = root
            .path()
            .join(crate::services::tui_prompt_dedupe::binding_events::BINDING_EVENTS_DIR)
            .join(format!("{channel}.log"));
        let (mut saved, mut restored) = (None, false);
        *log.2.lock().unwrap() = Some(Box::new(move |text| {
            if saved.is_none() && text.contains("missing-source evidence changed; recovering") {
                saved = Some(std::fs::read(&path).unwrap());
                std::fs::write(&path, b"").unwrap();
            } else if !restored
                && text.contains("stage=\"hosted\" status=\"start\"")
                && let Some(bytes) = &saved
            {
                std::fs::write(&path, bytes).unwrap();
                restored = true;
            }
        }));
    }
    let at_halt = Arc::new(std::sync::Mutex::new(None));
    if wake == Wake::EarlySource {
        let (store_root, kept, at_halt) =
            (root.path().to_path_buf(), saved.clone(), at_halt.clone());
        let source = source.clone();
        *log.1.lock().unwrap() = Some(Box::new(move || {
            *at_halt.lock().unwrap() = Some(retained_bytes(&store_root, channel, &source));
            std::fs::rename(kept, &source.path).unwrap();
        }));
    }
    let lose_source = matches!(
        wake,
        Wake::RuntimeSource | Wake::AbsentBoundRuntime | Wake::ClaudeDormant
    );
    if lose_source || followed_first {
        std::fs::rename(&saved, &source.path).unwrap();
    }
    let mut watched = source.clone();
    if wake == Wake::AbsentBoundRuntime {
        watched = transcript(root.path(), "bound.jsonl");
        bind(root.path(), channel, &pane, 1, Some(&source), &watched);
    } else if wake == Wake::HeldNewSource {
        bind(root.path(), channel, &pane, 1, None, &source);
    }
    let watched_kept = if wake == Wake::AbsentBoundRuntime {
        root.path().join("watched-kept")
    } else {
        saved.clone()
    };
    let _tracing = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(match wake {
                Wake::ClaudeFresh
                | Wake::ClaudeFreshAfterClear
                | Wake::ClaudeFailedPending
                | Wake::ClaudeFailedBeforeAttach
                | Wake::ClaudeRenumbered
                | Wake::ClaudeTmuxMissing => tracing::Level::TRACE,
                Wake::ReplayedBinding | Wake::InterruptedPresence => tracing::Level::DEBUG,
                _ => tracing::Level::INFO,
            })
            .with_writer(log.clone())
            .finish(),
    );
    let gate = crate::services::tui_o::ownership::gate("claude");
    gate.acquired();
    let mut handles = host::start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        || {
            parts_with_rest(
                &shared,
                &ProviderKind::Claude,
                None,
                Some(discord.http.clone()),
            )
        },
    );
    assert_eq!(handles.len(), 1);
    let generation = host::process_readiness().hosted_by(channel).unwrap();
    if followed_first {
        accepts(channel).await;
        let (native, path, nonce) = prepare_claude_start(root.path(), channel, &pane);
        std::fs::write(&path, b"").unwrap();
        let next =
            crate::services::tui_o::shadow::binding_reader::source_id_for(&native, &path).unwrap();
        let hook = p5::HookSignal::from_payload_for_test(
            "session_start",
            &json!({"transcript_path":path}),
        );
        let proposal = p5::Proposal {
            channel_id: channel,
            provider: "claude",
            tmux_session: &pane,
            session_id: Some(&native),
            path: path.to_str().unwrap(),
            replaced: None,
            cause: p5::CauseSource::Hook(p5::BindingCause::Startup),
            hook: Some(&hook),
        };
        crate::services::session_host::with_tmux_source_authority(&pane, |_| {
            assert_eq!(
                p5::record_verified(&proposal, &next).unwrap(),
                p5::Committed::Appended
            );
        });
        let transition = p5::records_strict(channel).unwrap().unwrap().pop().unwrap();
        assert_eq!(transition.seq, 2);
        assert_eq!(transition.old.as_ref(), Some(&source));
        assert_eq!(transition.execution_nonce.as_deref(), Some(nonce.as_str()));
        assert_eq!(
            p5::pinned_source(channel, &pane).unwrap(),
            Some(next.clone())
        );
        until(|| store.peek_binding_checkpoint(channel).unwrap() == Some(2)).await;
        assert!(
            !store
                .open_channel(&era, channel)
                .unwrap()
                .unwrap()
                .cursor(&source)
                .unwrap()
                .retired
        );
        std::fs::remove_file(&source.path).unwrap();
        until(|| log.count("writer actor stopped") == 1).await;
        accepts(channel).await;
        write_claude_reply(&path, &native, reply);
        until(|| {
            discord
                .posts
                .lock()
                .unwrap()
                .iter()
                .any(|post| post["content"] == reply)
        })
        .await;
        handles.remove(0).stop_and_join().await.unwrap();
        let recovered = store.open_channel(&era, channel).unwrap().unwrap();
        assert!(recovered.cursor(&source).unwrap().retired);
        assert!(recovered.cursor(&next).is_some());
        assert_eq!(recovered.binding_checkpoint().unwrap(), Some(2));
        assert_eq!(discord.posts.lock().unwrap().len(), 1);
        gate.lost();
        server.abort();
        pool.close().await;
        return;
    }
    let enable_launch = || {
        crate::services::hosted_admission::force_for_test(
            crate::services::hosted_admission::Admission::new(
                true,
                Some(root.path().join("never-stop")),
            ),
        )
    };
    if lose_source {
        accepts(channel).await;
        assert!(!retained_bytes(root.path(), channel, &watched).is_empty());
        let pause = (wake == Wake::ClaudeDormant).then(|| {
            use crate::services::discord::queue_dispatch::kickoff::install_owner_race_pause;
            let (arm, armed) = tokio::sync::oneshot::channel();
            *log.1.lock().unwrap() = Some(Box::new(move || {
                let barrier = install_owner_race_pause(
                    serenity::ChannelId::new(channel),
                    "activity_before_final_publication",
                );
                assert!(arm.send(barrier).is_ok());
            }));
            armed
        });
        std::fs::rename(&watched.path, &watched_kept).unwrap();
        if let Some(armed) = pause {
            let admission = enable_launch();
            let (entered, resume) = await_within(armed, WAIT_CAP).await.unwrap();
            await_within(entered.notified(), WAIT_CAP).await;
            expect_missing_route(channel, false).await;
            resume.notify_one();
            drop(admission);
        }
    }
    if dormant {
        if fresh_allowed {
            until(|| {
                store
                    .peek_cursors(channel)
                    .unwrap()
                    .iter()
                    .any(|cursor| cursor.source == source && cursor.retired)
            })
            .await;
            accepts(channel).await;
            expect_missing_route(channel, true).await;
        } else {
            until(|| log.count("POST result unknown after replay") > 0).await;
            assert!(!host::channel_accepts(channel));
        }
        assert_eq!(
            crate::services::tui_o::alarm::health_reasons()
                .contains(&format!("tui_o:halted:{channel}")),
            !fresh_allowed
        );
        assert_eq!(log.count("RetryCapReached"), 0);
        assert_eq!(
            host::process_readiness().hosted_by(channel),
            Some(generation)
        );
        handles.remove(0).stop_and_join().await.unwrap();
        let replay = store.open_channel(&era, channel).unwrap().unwrap();
        assert_eq!(replay.cursor(&source).unwrap().retired, fresh_allowed);
        assert_eq!(replay.ledger().unresolved().is_some(), !fresh_allowed);
        assert!(discord.posts.lock().unwrap().is_empty());
        gate.lost();
        server.abort();
        pool.close().await;
        return;
    }
    until(|| log.count("writer actor stopped") == 1).await;
    if tmux_only {
        until(|| log.count("missing-source retry remains parked") != 0).await;
        expect_missing_route(channel, false).await;
        handles.remove(0).stop_and_join().await.unwrap();
        assert!(!source.path.exists());
        let kept = store.open_channel(&era, channel).unwrap().unwrap();
        assert!(!kept.cursor(&source).unwrap().retired);
        pool.close().await;
        return;
    }
    if fresh {
        let allowed = fresh_allowed;
        use crate::services::turn_host::{HostedRefusal, TurnHost, for_turn};
        let admission = enable_launch();
        if allowed {
            until(|| log.count("missing-source retry remains parked") != 0).await;
            assert!(!host::channel_accepts(channel));
            assert!(matches!(
                intake_route::route("claude", channel),
                IntakeRoute::Hold(_)
            ));
            gate.lost();
            expect_missing_route(channel, false).await;
            gate.acquired();
            let policy = cutover::boot_snapshot().unwrap();
            let endpoint = crate::config::session_hosts::core_endpoint(channel).unwrap();
            let (database, session_key) = (&pool, key.as_str());
            let update_placed = |nonce: &str, state: Option<HostedState>, placed: bool| {
                let mut actual = record(&owner, nonce, state.unwrap_or(HostedState::Retired));
                actual.location = placed.then(|| HostedLocation {
                    host: "herdr_core".into(),
                    execution_node: endpoint.execution_node.clone(),
                    endpoint_config_key: endpoint.key.clone(),
                    socket_addr: endpoint.socket_path.display().to_string(),
                    named_session: crate::domain::provider::naming::build_hosted_session_name(
                        channel,
                    ),
                    pane_id: "fixture-pane".into(),
                });
                if !placed {
                    actual.expected = None;
                }
                sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE session_key=$1")
                    .bind(session_key)
                    .bind(state.map(|_| serde_json::to_value(&actual).unwrap()))
                    .execute(database)
            };
            let update = |nonce: &str, state| update_placed(nonce, state, true);
            for (nonce, state, allowed) in [
                (bound_nonce.as_str(), Some(HostedState::Bound), false),
                (bound_nonce.as_str(), Some(HostedState::Pending), false),
                (bound_nonce.as_str(), None, false),
                ("wrong-incarnation", Some(HostedState::Retired), false),
                (bound_nonce.as_str(), Some(HostedState::Retired), true),
            ] {
                update(nonce, state).await.unwrap();
                expect_missing_route(channel, allowed).await;
                if allowed {
                    policy.install_execution(channel, Some(Err("owner read failed".into())));
                    expect_missing_route(channel, false).await;
                    assert!(matches!(
                        for_turn(Some(&pool), &ProviderKind::Claude, channel, Some(&key)).await,
                        TurnHost::Refused(HostedRefusal::OWriterNotReady)
                    ));
                    policy.install_execution(channel, None);
                }
                if allowed && clear_first {
                    shared
                        .restart
                        .reconcile_done
                        .store(true, AtomicOrdering::Release);
                    let result = crate::services::discord::commands::ClearCommand::Text
                        .run(
                            &discord.http,
                            &shared,
                            &ProviderKind::Claude,
                            serenity::ChannelId::new(channel),
                            7,
                        )
                        .await
                        .unwrap();
                    assert!(result.confirmed(), "{}", result.reply());
                    assert!(matches!(
                        intake_route::route("claude", channel),
                        IntakeRoute::Hold(_)
                    ));
                }
                let judged =
                    for_turn(Some(&pool), &ProviderKind::Claude, channel, Some(&key)).await;
                if allowed {
                    assert!(matches!(judged, TurnHost::Hosted(_)), "{judged:?}");
                } else {
                    assert!(
                        matches!(judged, TurnHost::Refused(HostedRefusal::OWriterNotReady)),
                        "{judged:?}"
                    );
                }
            }
            if before_attach {
                update_placed(&bound_nonce, Some(HostedState::Retired), false)
                    .await
                    .unwrap();
                expect_missing_route(channel, false).await;
                let (native, pending_path, failed) =
                    prepare_claude_start(root.path(), channel, &pane);
                update_placed(&failed, Some(HostedState::Pending), false)
                    .await
                    .unwrap();
                expect_missing_route(channel, false).await;
                let previous = p5::records_strict(channel).unwrap().unwrap();
                assert_eq!(previous.len(), 1);
                assert_eq!(
                    previous[0].execution_nonce.as_deref(),
                    Some(bound_nonce.as_str())
                );
                update_placed(&failed, Some(HostedState::Retired), false)
                    .await
                    .unwrap();
                let other_project = root.path().join("projects/other-cwd");
                std::fs::create_dir(&other_project).unwrap();
                let foreign_path = other_project.join(format!("{native}.jsonl"));
                std::fs::write(&foreign_path, b"unsettled launch").unwrap();
                expect_missing_route(channel, false).await;
                std::fs::remove_file(&foreign_path).unwrap();
                expect_missing_route(channel, true).await;
                std::fs::write(&pending_path, b"").unwrap();
                expect_missing_route(channel, true).await;
                let TurnHost::Hosted(plan) =
                    for_turn(Some(&pool), &ProviderKind::Claude, channel, Some(&key)).await
                else {
                    panic!("the exact unplaced retired launch must reach the Hosted retry");
                };
                let row = plan.row.unwrap();
                let witness = crate::services::claude::hosted_turn::handoff::missing_relaunch_binding_for_test(
                    channel, &pane, &row.record,
                ).unwrap().unwrap();
                assert_eq!(previous.last(), Some(&witness));
                assert_eq!(p5::records_strict(channel).unwrap().unwrap(), previous);
            }
            if wake == Wake::ClaudeFailedPending {
                let (_, pending_path, failed) =
                    stat_claude_start(root.path(), channel, &pane, None);
                update(&failed, Some(HostedState::Pending)).await.unwrap();
                expect_missing_route(channel, false).await;
                update(&failed, Some(HostedState::Retired)).await.unwrap();
                std::fs::write(&pending_path, b"not empty").unwrap();
                expect_missing_route(channel, false).await;
                std::fs::write(&pending_path, b"").unwrap();
                expect_missing_route(channel, true).await;
                handles.remove(0).stop_and_join().await.unwrap();
                let reading = activity::reading_now(
                    &shared,
                    &ProviderKind::Claude,
                    serenity::ChannelId::new(channel),
                )
                .await;
                assert_eq!(
                    (reading.observed.activity, reading.observed.reason),
                    (Activity::Idle, "no_session")
                );
                assert_eq!(
                    reading.notice_observation().identity,
                    crate::services::discord::turn_presence::activity::notice_identity::ExecutionIdentity::Nonce(failed.clone())
                );
                p5::forget_channel_for_tests(channel);
                let parked = log.count("missing-source retry remains parked");
                handles = host::start_managed(
                    ShadowProvider::Claude,
                    true,
                    cutover::boot_ownership(),
                    || {
                        parts_with_rest(
                            &shared,
                            &ProviderKind::Claude,
                            None,
                            Some(discord.http.clone()),
                        )
                    },
                );
                assert_eq!(handles.len(), 1);
                until(|| log.count("missing-source retry remains parked") > parked).await;
                assert!(!host::channel_accepts(channel));
                assert!(
                    store
                        .peek_cursors(channel)
                        .unwrap()
                        .iter()
                        .any(|cursor| cursor.source == source && !cursor.retired)
                );
                expect_missing_route(channel, true).await;
                let TurnHost::Hosted(plan) =
                    for_turn(Some(&pool), &ProviderKind::Claude, channel, Some(&key)).await
                else {
                    panic!("the exact Retired Pending must reach the Hosted launch");
                };
                let row = plan.row.unwrap();
                let witness = crate::services::claude::hosted_turn::handoff::missing_relaunch_binding_for_test(
                    channel, &pane, &row.record,
                )
                .unwrap()
                .unwrap();
                assert_eq!(
                    p5::records_strict(channel).unwrap().unwrap().last(),
                    Some(&witness)
                );
                assert_eq!(witness.execution_nonce.as_deref(), Some(failed.as_str()));
                assert!(matches!(witness.new, p5::BindingTarget::Pending { .. }));
            }
        } else {
            until(|| log.count("POST result unknown after replay") == 1).await;
            assert!(matches!(
                intake_route::for_input_placement("claude", channel).await,
                IntakeRoute::Hold(_)
            ));
        }
        drop(admission);
        let warm = clear_first || before_attach || renumbered || wake == Wake::ClaudeFailedPending;
        let parked = log.count("missing-source retry remains parked");
        let (native, path, nonce) =
            stat_claude_start(root.path(), channel, &pane, warm.then_some(reply));
        let records = || p5::records_strict(channel).unwrap().unwrap();
        assert_eq!(
            crate::services::tui_prompt_dedupe::resolve_tmux_session_name("claude", &native)
                .as_deref(),
            Some(pane.as_str())
        );
        let pending_seq = if warm {
            None
        } else {
            let pending = records().pop().unwrap();
            assert_eq!(pending.execution_nonce.as_deref(), Some(nonce.as_str()));
            assert_eq!(pending.old.as_ref(), Some(&pinned));
            assert_eq!(
                pending.new,
                p5::BindingTarget::Pending {
                    payload_session_id: native.clone(),
                    payload_transcript_path: Some(path.display().to_string()),
                }
            );
            write_claude_reply(&path, &native, reply);
            register_claude_stat(&pane, &path, &native);
            Some(pending.seq)
        };
        let next =
            crate::services::tui_o::shadow::binding_reader::source_id_for(&native, &path).unwrap();
        let before = records();
        let stat = before.last().unwrap();
        assert_eq!(stat.execution_nonce.as_deref(), Some(nonce.as_str()));
        assert_eq!(stat.old.as_ref(), Some(&pinned));
        assert_eq!(
            stat.new,
            match pending_seq {
                Some(pending) => p5::BindingTarget::Resolved {
                    pending_seq: pending,
                    source: next.clone(),
                },
                None => p5::BindingTarget::Source(next.clone()),
            }
        );
        if allowed {
            until(|| log.count("missing-source retry remains parked") > parked).await;
        }
        assert!(!host::channel_accepts(channel));
        assert_eq!(p5::pinned_source(channel, &pane).unwrap(), None);
        let restart_checkpoint = Arc::new(std::sync::Mutex::new(None));
        if wake == Wake::ClaudeFresh {
            use crate::services::tui_o::store::{STORE_DIR_NAME, rotation::CHECKPOINT_FILE};
            assert_eq!(store.peek_binding_checkpoint(channel).unwrap(), Some(0));
            assert!(
                store
                    .peek_cursors(channel)
                    .unwrap()
                    .iter()
                    .any(|cursor| cursor.source == source && !cursor.retired)
            );
            let path = root
                .path()
                .join(STORE_DIR_NAME)
                .join(channel.to_string())
                .join(CHECKPOINT_FILE);
            let checkpoint = Arc::clone(&restart_checkpoint);
            log.on_step(move |text| {
                if text.contains("stage=\"hosted\" status=\"start\"") {
                    let bytes = std::fs::read(&path).unwrap();
                    *checkpoint.lock().unwrap() =
                        Some(serde_json::from_slice::<serde_json::Value>(&bytes).unwrap());
                }
            });
        }
        let mut binding_changes = p5::subscribe_binding_events(channel).unwrap();
        assert_eq!(*binding_changes.borrow_and_update(), stat.seq);
        let hook = p5::HookSignal::from_payload_for_test(
            "user_prompt_submit",
            &json!({"transcript_path":path}),
        );
        let verify = || {
            crate::services::session_host::with_tmux_source_authority(&pane, |authority| {
                crate::services::tui_prompt_dedupe::reclaim_with_current_prompt(
                    authority, &native, &hook,
                )
                .unwrap()
            })
        };
        assert!(!verify());
        let verified = records();
        let [latest] = verified.strip_prefix(before.as_slice()).unwrap() else {
            panic!("exactly one verified record must follow the launch stat");
        };
        assert_eq!(latest.execution_nonce.as_deref(), Some(nonce.as_str()));
        assert_eq!(latest.old.as_ref(), Some(&next));
        assert_eq!(latest.new, p5::BindingTarget::Source(next.clone()));
        assert_eq!(latest.cause, p5::BindingCause::SameSessionVerified);
        assert!(binding_changes.has_changed().unwrap());
        assert_eq!(*binding_changes.borrow_and_update(), latest.seq);
        assert_eq!(
            latest.evidence.hook_event.as_deref(),
            Some("user_prompt_submit")
        );
        assert!(!verify());
        assert_eq!(records(), verified);
        assert_eq!(
            p5::pinned_source(channel, &pane).unwrap().as_ref(),
            Some(&next)
        );
        if allowed {
            accepts(channel).await;
            if wake == Wake::ClaudeFresh {
                assert_eq!(
                    restart_checkpoint.lock().unwrap().as_ref(),
                    Some(&json!({
                        "channel": channel,
                        "seq": pending_seq.unwrap() - 1,
                        "atomic": true,
                    })),
                );
            }
            assert!(
                !crate::services::tui_o::alarm::health_reasons()
                    .contains(&format!("tui_o:halted:{channel}"))
            );
            until(|| {
                discord
                    .posts
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|post| post["content"] == reply)
            })
            .await;
        }
        handles.remove(0).stop_and_join().await.unwrap();
        let recovered = store.open_channel(&era, channel).unwrap().unwrap();
        assert_eq!(recovered.cursor(&source).unwrap().retired, allowed);
        if renumbered {
            assert!(recovered.cursor(&pinned).is_none());
        }
        assert_eq!(
            log.count("writer actor stopped"),
            1 + usize::from(wake == Wake::ClaudeFailedPending)
        );
        assert!(!source.path.exists());
        if allowed {
            assert!(recovered.cursor(&next).is_some());
            assert_eq!(recovered.binding_checkpoint().unwrap(), Some(latest.seq));
            assert_eq!(
                recovered.ledger().piece(0).unwrap().outcome,
                Some(PieceOutcome::Posted(9000))
            );
            assert!(matches!(
                recovered.ledger().piece(1).unwrap().outcome,
                Some(PieceOutcome::Posted(_))
            ));
            let mut restarted = host::start_managed(
                ShadowProvider::Claude,
                true,
                cutover::boot_ownership(),
                || {
                    parts_with_rest(
                        &shared,
                        &ProviderKind::Claude,
                        None,
                        Some(discord.http.clone()),
                    )
                },
            );
            assert_eq!(restarted.len(), 1);
            accepts(channel).await;
            restarted.remove(0).stop_and_join().await.unwrap();
            assert_eq!(
                log.count("writer actor stopped"),
                1 + usize::from(wake == Wake::ClaudeFailedPending)
            );
            let posts = discord.posts.lock().unwrap();
            assert_eq!(posts.len(), 1);
            assert_eq!(posts[0]["content"], reply);
        } else {
            assert_eq!(recovered.ledger().unresolved().unwrap().0, 0);
            assert!(discord.posts.lock().unwrap().is_empty());
            assert_eq!(log.count("stage=\"hosted\" status=\"start\""), 1);
        }
        gate.lost();
        server.abort();
        pool.close().await;
        return;
    }
    if matches!(wake, Wake::RuntimeSource) || absent {
        let held = retained_bytes(root.path(), channel, &watched);
        for (path, hash) in original.iter().filter(|_| wake != Wake::AbsentBoundRuntime) {
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                assert_eq!(
                    held.get(path),
                    Some(hash),
                    "live capture must preserve its cursor"
                );
            }
        }
        original = held;
    }
    let tui_o = TuiOConfig::default();
    if absent {
        let mut successor = host::start_managed(
            ShadowProvider::Claude,
            true,
            cutover::boot_ownership(),
            || {
                parts_with_rest(
                    &shared,
                    &ProviderKind::Claude,
                    None,
                    Some(discord.http.clone()),
                )
            },
        );
        assert_eq!(
            successor.len(),
            1,
            "the sessionless host must release its first claim"
        );
        accepts(channel).await;
        assert!(!handles[0].live());
        assert_ne!(
            host::process_readiness().hosted_by(channel),
            Some(generation)
        );
        assert_eq!(log.count("stage=\"hosted\" status=\"start\""), 2);
        assert_eq!(retained_bytes(root.path(), channel, &watched), original);
        assert!(
            !crate::services::tui_o::alarm::health_reasons()
                .contains(&format!("tui_o:halted:{channel}"))
        );
        handles.remove(0).stop_and_join().await.unwrap();
        successor.remove(0).stop_and_join().await.unwrap();
        assert!(!host::process_readiness().is_hosted(channel));
        gate.lost();
        server.abort();
        pool.close().await;
        eprintln!(
            "MISSING_HALT_CASE role={role} wake={wake:?} boots=2 existing sessionless recovery preserved PG=real skip=0"
        );
        return;
    }
    for _ in 0..if wake == Wake::EarlySource { 0 } else { 4 } {
        super::super::super::super::super::owner_cleanup::refresh_writers(
            &shared,
            &ProviderKind::Claude,
            Some(&tui_o),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    let stable = activity::reading_now(
        &shared,
        &ProviderKind::Claude,
        serenity::ChannelId::new(channel),
    )
    .await;
    assert_eq!(stable.observed.activity, Activity::Unknown);
    eprintln!(
        "MISSING_HALT_STABLE role={role} wake={wake:?} boots={} halts={} generation={:?} presence={:?}",
        log.count("stage=\"hosted\" status=\"start\""),
        log.count("writer actor stopped"),
        host::process_readiness().hosted_by(channel),
        stable.observed
    );
    assert_eq!(
        log.count("writer actor stopped"),
        1,
        "unchanged Missing/Unknown must halt once"
    );
    assert_eq!(
        host::process_readiness().hosted_by(channel),
        Some(generation),
        "unchanged Missing/Unknown must retain its claim"
    );
    assert!(handles[0].live(), "halted host must wait with its claim");
    if wake != Wake::EarlySource {
        assert!(!host::channel_accepts(channel));
    }
    if wake != Wake::EarlySource {
        assert_eq!(
            log.count("stage=\"hosted\" status=\"start\""),
            1,
            "unchanged observation must not boot an actor"
        );
    }
    let halted = if wake == Wake::EarlySource {
        at_halt
            .lock()
            .unwrap()
            .take()
            .expect("the halt hook must have run")
    } else {
        retained_bytes(root.path(), channel, &source)
    };
    assert_eq!(halted, original);
    if matches!(wake, Wake::Stop | Wake::Retire | Wake::Replaced) {
        if wake == Wake::Retire {
            cutover::boot_snapshot()
                .unwrap()
                .execution(channel)
                .unwrap()
                .permit
                .unwrap()
                .gate()
                .close();
            until(|| !host::process_readiness().is_hosted(channel)).await;
        } else if wake == Wake::Replaced {
            std::fs::write(&source.path, b"{}\n{}\n").unwrap();
            until(|| log.count("writer actor stopped") == 2).await;
            assert!(
                handles[0].live(),
                "unsafe replacement keeps the original claim quarantined"
            );
            assert_eq!(log.count("stage=\"hosted\" status=\"start\""), 2);
        }
        handles.remove(0).stop_and_join().await.unwrap();
        assert!(!host::process_readiness().is_hosted(channel));
        assert!(!host::channel_accepts(channel));
        assert!(
            crate::services::tui_o::alarm::health_reasons()
                .contains(&format!("tui_o:halted:{channel}"))
        );
        assert_eq!(retained_bytes(root.path(), channel, &source), original);
        assert!(discord.posts.lock().unwrap().is_empty());
        gate.lost();
        eprintln!("MISSING_HALT_CASE role={role} wake={wake:?} PG=real skip=0");
        server.abort();
        pool.close().await;
        return;
    }
    if matches!(wake, Wake::Binding | Wake::ReplayedBinding) {
        use crate::services::tui_prompt_dedupe::binding_events as p5;
        let dir = root.path().join(p5::BINDING_EVENTS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let now = chrono::Utc::now();
        let mut event = p5::BindingEvent {
            seq: 1,
            channel_id: channel,
            provider: "claude".into(),
            tmux_session: pane.clone(),
            execution_nonce: Some("durable-new-incarnation".into()),
            old: None,
            new: p5::BindingTarget::Source(source.clone()),
            cause: p5::BindingCause::Startup,
            parent_hint: None,
            evidence: p5::BindingEvidence {
                hook_event: Some("SessionStart".into()),
                received_at: now,
            },
            committed_at: now,
        };
        let path = dir.join(format!("{channel}.log"));
        std::fs::write(
            &path,
            format!("{}\n", serde_json::to_string(&event).unwrap()),
        )
        .unwrap();
        until(|| log.count("writer actor stopped") >= 2).await;
        event.seq = 2;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(file, "{}", serde_json::to_string(&event).unwrap()).unwrap();
        event.seq = 3;
        event.new = p5::BindingTarget::Rejected {
            payload_session_id: "rejected".into(),
            payload_transcript_path: None,
            reason: "audit only".into(),
        };
        writeln!(file, "{}", serde_json::to_string(&event).unwrap()).unwrap();
        file.sync_all().unwrap();
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert_eq!(
            log.count("stage=\"hosted\" status=\"start\""),
            2,
            "duplicate binding and reject audit must not wake"
        );
    }
    if wake == Wake::Source && role == "gateway" {
        sqlx::query("ALTER TABLE sessions RENAME TO sessions_temporarily_unreadable")
            .execute(&pool)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let failed = activity::reading_now(
            &shared,
            &ProviderKind::Claude,
            serenity::ChannelId::new(channel),
        )
        .await;
        assert!(
            matches!(
                failed.observed.reason,
                "session_probe_failed" | "probe_failed"
            ),
            "a real PG read must fail: {:?}",
            failed.observed
        );
        sqlx::query("ALTER TABLE sessions_temporarily_unreadable RENAME TO sessions")
            .execute(&pool)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(
            log.count("stage=\"hosted\" status=\"start\""),
            1,
            "PG read failure and recovery must not create evidence"
        );
    }
    if wake == Wake::InterruptedPresence {
        let mut retired = record(&owner, "orphan-execution", HostedState::Retired);
        let endpoint = crate::config::session_hosts::core_endpoint(channel).unwrap();
        retired.location = Some(HostedLocation {
            host: "herdr_core".into(),
            execution_node: endpoint.execution_node,
            endpoint_config_key: endpoint.key,
            socket_addr: endpoint.socket_path.display().to_string(),
            named_session: crate::domain::provider::naming::build_hosted_session_name(channel),
            pane_id: "orphan-pane".into(),
        });
        sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE session_key=$1")
            .bind(&key)
            .bind(serde_json::to_value(retired).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        accepts(channel).await;
        assert_eq!(
            outage_stage.load(AtomicOrdering::SeqCst),
            1,
            "the retry must wait for actual PG metadata recovery before booting"
        );
        assert_eq!(log.count("writer actor stopped"), 1);
        assert_eq!(retained_bytes(root.path(), channel, &source), original);
    } else if wake == Wake::HeldNewSource {
        let next = transcript(root.path(), "next.jsonl");
        bind(root.path(), channel, &pane, 2, Some(&source), &next);
        accepts(channel).await;
    } else if source_returns {
        if wake != Wake::EarlySource {
            std::fs::rename(&saved, &source.path).unwrap();
        }
        if !matches!(wake, Wake::Binding | Wake::ReplayedBinding) {
            accepts(channel).await;
        }
    } else {
        let mut successor = record(&owner, "new-execution", HostedState::Pending);
        sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE session_key=$1")
            .bind(&key)
            .bind(serde_json::to_value(&successor).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        until(|| log.count("writer actor stopped") >= 2).await;
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert_eq!(
            log.count("stage=\"hosted\" status=\"start\""),
            2,
            "a new nonce permits exactly one failed retry"
        );
        successor.state = HostedState::Retired;
        let endpoint = crate::config::session_hosts::core_endpoint(channel).unwrap();
        successor.location = Some(HostedLocation {
            host: "herdr_core".into(),
            execution_node: endpoint.execution_node,
            endpoint_config_key: endpoint.key,
            socket_addr: endpoint.socket_path.display().to_string(),
            named_session: crate::domain::provider::naming::build_hosted_session_name(channel),
            pane_id: "orphan-pane".into(),
        });
        sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE session_key=$1")
            .bind(&key)
            .bind(serde_json::to_value(&successor).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(retained_bytes(root.path(), channel, &source), original);
    }
    if wake == Wake::AlternatingReasons {
        use crate::services::tui_o::store::fault::{self, Keep, Step};
        let spool = root.path().join(format!("o_store/{channel}/spool"));
        let kind = std::io::ErrorKind::StorageFull;
        let full = fault::plant(&spool, Step::Append(Keep::Nothing), kind, None);
        let mut transcript = std::fs::OpenOptions::new()
            .append(true)
            .open(&source.path)
            .unwrap();
        writeln!(transcript, "{{}}").unwrap();
        until(|| log.count("waiting to replay after a transient store halt") == 1).await;
        let halt_notices = async |expected: i64| {
            let sent = async {
                while sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM message_outbox WHERE source='tui_o_alarm'
                     AND reason_code='tui_o.writer_alarm.halted' AND target=$1",
                )
                .bind(format!("channel:{channel}"))
                .fetch_one(&pool)
                .await
                .unwrap()
                    != expected
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(20), sent)
                .await
                .unwrap_or_else(|_| panic!("{expected} halt notices"));
        };
        halt_notices(1).await;
        drop(full);
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::time::resume();
        accepts(channel).await;
        std::fs::rename(&source.path, &saved).unwrap();
        until(|| log.count("writer actor stopped") == 3).await;
        std::fs::rename(&saved, &source.path).unwrap();
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert!(!host::channel_accepts(channel));
        halt_notices(2).await;
        assert_eq!(log.count("stage=\"hosted\" status=\"start\""), 3);
        assert!(
            crate::services::tui_o::alarm::health_reasons()
                .contains(&format!("tui_o:halted:{channel}"))
        );
        handles.remove(0).stop_and_join().await.unwrap();
        gate.lost();
        server.abort();
        pool.close().await;
        return;
    }
    assert_eq!(
        host::process_readiness().hosted_by(channel),
        Some(generation)
    );
    let quarantined = matches!(wake, Wake::Presence | Wake::Binding | Wake::ReplayedBinding);
    if quarantined {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::time::resume();
        assert!(!host::channel_accepts(channel));
    }
    assert_eq!(log.count("stage=\"hosted\" status=\"start\""), 2);
    assert_eq!(
        crate::services::tui_o::alarm::health_reasons()
            .contains(&format!("tui_o:halted:{channel}")),
        quarantined,
    );
    assert!(
        !store
            .open_channel(&era, channel)
            .unwrap()
            .unwrap()
            .cursor(&source)
            .unwrap()
            .retired
    );
    assert!(discord.posts.lock().unwrap().is_empty());
    handles.remove(0).stop_and_join().await.unwrap();
    assert!(!host::process_readiness().is_hosted(channel));
    gate.lost();
    eprintln!(
        "MISSING_HALT_CASE role={role} source_returns={source_returns} generation={generation} boots={} skip=0 PG=real",
        log.count("stage=\"hosted\" status=\"start\"")
    );
    server.abort();
    if let Some(guard) = outage.take() {
        guard.finish();
    }
    pool.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn dormant_claude_retires_the_disappeared_source_and_resumes_pg() {
    if isolated(concat!(
        module_path!(),
        "::dormant_claude_retires_the_disappeared_source_and_resumes_pg"
    )) {
        scenario("gateway", Wake::ClaudeDormant).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn dormant_claude_retires_the_missing_source_at_boot_pg() {
    if isolated(concat!(
        module_path!(),
        "::dormant_claude_retires_the_missing_source_at_boot_pg"
    )) {
        scenario("gateway", Wake::ClaudeDormantAtBoot).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn dormant_claude_preserves_unresolved_post_and_holds_pg() {
    if isolated(concat!(
        module_path!(),
        "::dormant_claude_preserves_unresolved_post_and_holds_pg"
    )) {
        scenario("gateway", Wake::ClaudeDormantUnknownPost).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_deleted_claude_source_admits_one_fresh_binding_and_posts_once_pg() {
    if isolated(concat!(
        module_path!(),
        "::a_deleted_claude_source_admits_one_fresh_binding_and_posts_once_pg"
    )) {
        scenario("gateway", Wake::ClaudeFresh).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn clear_then_fresh_claude_source_retires_the_missing_writer_cursor_pg() {
    if isolated(concat!(
        module_path!(),
        "::clear_then_fresh_claude_source_retires_the_missing_writer_cursor_pg"
    )) {
        scenario("gateway", Wake::ClaudeFreshAfterClear).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_retired_claude_pending_can_retry_after_writer_restart_pg() {
    if isolated(concat!(
        module_path!(),
        "::a_retired_claude_pending_can_retry_after_writer_restart_pg"
    )) {
        scenario("gateway", Wake::ClaudeFailedPending).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn claude_missing_retires_the_predecessor_after_following_its_successor_pg() {
    if isolated(concat!(
        module_path!(),
        "::claude_missing_retires_the_predecessor_after_following_its_successor_pg"
    )) {
        scenario("gateway", Wake::ClaudeFollowedBeforeMissing).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn claude_missing_uses_the_renumbered_pin_but_retires_the_original_cursor_pg() {
    if isolated(concat!(
        module_path!(),
        "::claude_missing_uses_the_renumbered_pin_but_retires_the_original_cursor_pg"
    )) {
        scenario("gateway", Wake::ClaudeRenumbered).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn unplaced_claude_launch_without_a_pending_binding_can_retry_pg() {
    if isolated(concat!(
        module_path!(),
        "::unplaced_claude_launch_without_a_pending_binding_can_retry_pg"
    )) {
        scenario("gateway", Wake::ClaudeFailedBeforeAttach).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_missing_tmux_source_never_opens_the_hosted_intake_exception_pg() {
    if isolated(concat!(
        module_path!(),
        "::a_missing_tmux_source_never_opens_the_hosted_intake_exception_pg"
    )) {
        scenario("gateway", Wake::ClaudeTmuxMissing).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_deleted_claude_source_with_unknown_post_stays_quarantined_pg() {
    if isolated(concat!(
        module_path!(),
        "::a_deleted_claude_source_with_unknown_post_stays_quarantined_pg"
    )) {
        scenario("gateway", Wake::ClaudeUnknownPost).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_gateway_source_reappears_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_gateway_source_reappears_pg"
    )) {
        scenario("gateway", Wake::Source).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_gateway_presence_changes_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_gateway_presence_changes_pg"
    )) {
        scenario("gateway", Wake::Presence).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_durable_binding_retries_once_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_durable_binding_retries_once_pg"
    )) {
        scenario("gateway", Wake::Binding).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_source_returns_before_wait_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_source_returns_before_wait_pg"
    )) {
        scenario("gateway", Wake::EarlySource).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_runtime_loss_holds_claim_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_runtime_loss_holds_claim_pg"
    )) {
        scenario("gateway", Wake::RuntimeSource).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_stop_releases_claim_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_stop_releases_claim_pg"
    )) {
        scenario("gateway", Wake::Stop).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_execution_retirement_releases_claim_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_execution_retirement_releases_claim_pg"
    )) {
        scenario("worker", Wake::Retire).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_replaced_path_keeps_existing_stop_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_replaced_path_keeps_existing_stop_pg"
    )) {
        scenario("gateway", Wake::Replaced).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_replayed_binding_is_not_new_evidence_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_replayed_binding_is_not_new_evidence_pg"
    )) {
        scenario("gateway", Wake::ReplayedBinding).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_retry_waits_for_current_pg_publication_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_retry_waits_for_current_pg_publication_pg"
    )) {
        scenario("gateway", Wake::InterruptedPresence).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_sessionless_bound_runtime_loss_keeps_main_recovery_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_sessionless_bound_runtime_loss_keeps_main_recovery_pg"
    )) {
        scenario("gateway", Wake::AbsentBoundRuntime).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_halt_same_nonce_new_source_retries_pg() {
    if isolated(concat!(
        module_path!(),
        "::missing_halt_same_nonce_new_source_retries_pg"
    )) {
        scenario("gateway", Wake::HeldNewSource).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn each_halt_reason_restarts_once_before_its_repeat_isolates_pg() {
    if isolated(concat!(
        module_path!(),
        "::each_halt_reason_restarts_once_before_its_repeat_isolates_pg"
    )) {
        scenario("gateway", Wake::AlternatingReasons).await;
    }
}
