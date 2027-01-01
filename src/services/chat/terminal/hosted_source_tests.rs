#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use adk_engine::services::session_selector_validity::selected_provider_session;

use sqlx::PgPool;

use crate::db::dispatched_sessions::hosted_execution::test_support::owner;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedCasOutcome, HostedLookup, HostedOwner, HostedRecord,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedLocation, HostedState, retire_pg};
use crate::db::dispatched_sessions::load_provider_session_ids_pg;
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::chat::recovery::{host_reconcile::HostReconcile, hosted_attach::*};
use crate::services::claude::hosted_turn::load;
use crate::services::claude_tui::hook_server::observation_ingress::tests::{Ingress, events, uuid};
use crate::services::hosted_launch::{
    HostedLaunchCommand, HostedLaunchEndpoint, HostedLaunchOutcome, HostedLaunchRequest,
};
use crate::services::session_host::HostedMismatch;
use crate::services::session_host::HostedPaneEvidence;
use crate::services::session_host::ServerWitness;
use crate::services::session_host::{
    self, HostedEndpointId, HostedExecutionMatch, HostedExecutionReader, HostedPaneReading,
    with_tmux_source_authority,
};
use crate::services::session_host::{
    HostKind, hosted_turn_launch::tests::start_session, registry::session_core_rig_tests::FakeCore,
};
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::writer::host::test_io::{BindingLogHost, Posts};
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use crate::services::tui_prompt_dedupe::binding_events::{APPEND_FAULT, BindingEvent};
use crate::services::tui_prompt_dedupe::{
    self as dedupe, TuiRuntimeBinding,
    binding_events::{self, BindingTarget, SourceId},
};
use crate::services::tui_prompt_dedupe::{
    register_tmux_runtime_binding, runtime_binding_for_tmux_session,
};
use HostedExecutionMatch::{Match, Mismatch};

const CHANNEL: &str = "900000000084795001";
const PANE: &str = "t0";

pub(crate) struct Pane {
    id: &'static str,
    endpoint: Option<HostedEndpointId>,
    reading: HostedPaneReading,
}

impl HostedExecutionReader for Pane {
    fn endpoint(&self) -> Option<&HostedEndpointId> {
        self.endpoint.as_ref()
    }

    fn read_pane(&self, pane_id: &str) -> HostedPaneReading {
        assert_eq!(pane_id, self.id, "only the stored pane is read");
        let ported = crate::services::session_host::recover_in_effect();
        assert!(ported, "the pane is read only through the recover port");
        self.reading.clone()
    }

    fn read_pane_with_peer(&self, pane: &str) -> (HostedPaneReading, Option<ServerWitness>) {
        (self.read_pane(pane), Some(ServerWitness::for_test(1)))
    }

    fn reconnect_scope_is_current(&self) -> bool {
        true
    }
}

pub(crate) struct Hosted {
    pub(crate) ingress: Ingress,
    pub(crate) rt: tokio::runtime::Runtime,
    db: Option<crate::db::test_postgres_db::TestPostgresDb>,
    pub(crate) pool: PgPool,
    pub(crate) owner: HostedOwner,
    pub(crate) channel: u64,
    location: Option<HostedLocation>,
    _core: Option<FakeCore>,
    _root: crate::config::TestRuntimeRootGuard,
}

impl Hosted {
    pub(crate) fn new(tag: &str) -> Self {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        Self::with_runtime(tag, rt)
    }

    fn with_runtime(tag: &str, rt: tokio::runtime::Runtime) -> Self {
        Self::with_provider(tag, rt, &ProviderKind::Claude)
    }

    fn with_provider(tag: &str, rt: tokio::runtime::Runtime, provider: &ProviderKind) -> Self {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let ingress = Ingress::new();
        let mut owner = owner(CHANNEL);
        owner.provider = provider.as_str().to_owned();
        owner.logical_key = format!("AgentDesk-{provider}-p7s-{tag}", provider = owner.provider);
        let (db, pool) = rt.block_on(async {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id, hosted_execution)
                 VALUES ($1, $4, 'idle', 'discord_channel', $2, $3, NULL)",
            )
            .bind(format!(
                "{}/{}/test-node:{}",
                owner.provider, owner.discord_token_hash, owner.logical_key
            ))
            .bind(&owner.discord_token_hash)
            .bind(CHANNEL)
            .bind(&owner.provider)
            .execute(&pool)
            .await
            .unwrap();
            (db, pool)
        });
        Self {
            ingress,
            rt,
            db: Some(db),
            pool,
            owner,
            channel: CHANNEL.parse().unwrap(),
            location: None,
            _core: None,
            _root: root,
        }
    }

    fn logical(&self) -> &str {
        &self.owner.logical_key
    }

    pub(crate) fn launch(&mut self, session: &str) -> String {
        self.launch_with_root(session, None)
    }

    fn launch_with_root(&mut self, session: &str, root: Option<PathBuf>) -> String {
        let host = FakeCore::start(HostKind::HerdrCore);
        host.world().pid = Some(std::process::id());
        let endpoint = HostedLaunchEndpoint {
            execution_node: self.owner.owner_node.clone(),
            config_key: "core".into(),
            socket_addr: host.socket().display().to_string(),
            session_name: "agentdesk".into(),
        };
        let provider_root = root;
        let codex = self.owner.provider == ProviderKind::Codex.as_str();
        let id = session.to_owned();
        let dir = self.ingress.path("cwd").with_extension("");
        std::fs::create_dir_all(&dir).unwrap();
        let prepare = move |prepared: &PreparedIncarnation| -> Result<HostedLaunchCommand, String> {
            if codex {
                return Ok(HostedLaunchCommand {
                    cwd: dir.clone(),
                    command: "true".into(),
                });
            }
            let config = crate::services::claude_tui::session::ClaudeTuiLaunchConfig {
                tmux_session_name: prepared.context.tmux_session.clone(),
                working_dir: dir.clone(),
                claude_bin: crate::services::claude_command::ClaudeBinary::from_fixture_path(
                    "/usr/local/bin/claude",
                ),
                agentdesk_exe: PathBuf::from("/usr/local/bin/agentdesk"),
                hook_endpoint: "http://127.0.0.1:1".into(),
                session_id: id,
                system_prompt: None,
                model: None,
                resume: false,
            };
            let files = crate::services::claude_tui::session::prepare_claude_tui_launch_with_continuation_owner(&config, Default::default(), false)?;
            Ok(HostedLaunchCommand {
                cwd: dir.clone(),
                command: format!("bash {}", files.launch_script_path.display()),
            })
        };
        let launch = HostedLaunchRequest {
            child: None,
            endpoint: Some(endpoint),
            owner: self.owner.clone(),
            channel_id: Some(self.channel),
            expected_native_session_id: Some(session.to_owned()),
            resume: false,
            provider_root,
            resume_start: None,
        };
        let outcome = self
            .rt
            .block_on(start_session(&self.pool, launch, prepare, None));
        let Ok(HostedLaunchOutcome::Launched {
            execution_nonce,
            location,
        }) = outcome
        else {
            panic!("{outcome:?}");
        };
        self.location = Some(location);
        self._core = Some(host);
        execution_nonce
    }

    pub(crate) fn pane(&self, nonce: &str, change: impl FnOnce(&mut HostedPaneEvidence)) -> Pane {
        let HostedRecord::Known(record) = HostedRecord::decode(self.row().1.as_ref()) else {
            panic!()
        };
        let stamps = record.expected.unwrap();
        let mut evidence = HostedPaneEvidence {
            binding_nonce: Some(nonce.to_owned()),
            root: Some(stamps.root),
            provider_process: Some(stamps.provider_process),
            agent_session_id: None,
        };
        change(&mut evidence);
        let location = self.location.as_ref().unwrap();
        Pane {
            id: PANE,
            endpoint: Some(HostedEndpointId::of(location)),
            reading: HostedPaneReading::Present(evidence),
        }
    }

    pub(crate) fn launched(&self, nonce: &str, session: &str, reader: &Pane) -> HostedSourceAttach {
        let transcript = self.ingress.path(session);
        let (pool, owner, channel) = (&self.pool, &self.owner, self.channel);
        self.rt.block_on(attach_launched_hosted_source(
            pool,
            owner,
            channel,
            nonce,
            session,
            &transcript,
            reader,
        ))
    }

    fn row(&self) -> (Option<HostedState>, Option<Value>) {
        let raw: Option<Value> = self.rt.block_on(async {
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1")
                .bind(CHANNEL)
                .fetch_one(&self.pool)
                .await
                .unwrap()
        });
        let state = match HostedRecord::decode(raw.as_ref()) {
            HostedRecord::Known(record) => Some(record.state),
            _ => None,
        };
        (state, raw)
    }

    fn retire(&self) {
        self.rt.block_on(async {
            sqlx::query("UPDATE sessions SET hosted_execution = NULL WHERE channel_id = $1")
                .bind(CHANNEL)
                .execute(&self.pool)
                .await
                .unwrap();
        });
    }

    fn log(&self) -> Vec<BindingEvent> {
        events(self.channel)
            .into_iter()
            .filter(|event| event.tmux_session == self.owner.logical_key)
            .collect()
    }

    pub(crate) fn bound(&self) -> Option<TuiRuntimeBinding> {
        runtime_binding_for_tmux_session(self.logical())
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        let db = self.db.take().unwrap();
        let pool = self.pool.clone();
        self.rt.block_on(async {
            pool.close().await;
            db.drop().await;
        });
    }
}

fn source_of(event: &BindingEvent) -> Option<&SourceId> {
    match &event.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => Some(source),
        _ => None,
    }
}

#[test]
fn hosted_launch_attach_logs_before_it_publishes_and_binds_only_on_its_own_source_pg() {
    {
        let hosted = &mut Hosted::new("fresh");
        assert!(hosted.owner.channel_id.starts_with("900000000084"));
        assert_eq!(hosted.owner.channel_id, hosted.channel.to_string());
        let a = uuid();
        let nonce = hosted.launch(&a);
        let transcript = hosted.ingress.transcript(&a);
        let reader = hosted.pane(&nonce, |e| e.agent_session_id = Some(a.clone()));
        let attached = hosted.launched(&nonce, &a, &reader);
        let published = HostedSourceAttach::Published {
            bound: true,
            agent_agrees: Some(true),
        };
        assert_eq!(attached, published);
        assert_eq!(hosted.row().0, Some(HostedState::Bound));
        let log = hosted.log();
        let latest = log.last().unwrap();
        assert_eq!(latest.execution_nonce.as_deref(), Some(nonce.as_str()));
        let meta = std::fs::metadata(&transcript).unwrap();
        let (dev, ino) = file_identity(&meta);
        let source = SourceId {
            session_id: a.clone(),
            path: transcript.clone(),
            dev,
            ino,
        };
        assert_eq!(
            source_of(latest),
            Some(&source),
            "no pane or socket in the SourceId"
        );
        assert_eq!(
            hosted.bound().unwrap().output_path,
            transcript.display().to_string()
        );
        drop(reader);
    }
    {
        let hosted = &mut Hosted::new("foreign-first");
        let session = uuid();
        let nonce = hosted.launch(&session);
        std::fs::write(
            hosted.ingress.path(&session),
            format!("{}\n", json!({"type": "mode", "sessionId": uuid()})),
        )
        .unwrap();
        let reader = hosted.pane(&nonce, |_| {});
        let attached = hosted.launched(&nonce, &session, &reader);
        assert_eq!(hosted.saved_session(), None, "{attached:?}");
        assert_eq!(hosted.row().0, Some(HostedState::Pending));
    }
    {
        let hosted = &mut Hosted::new("cold");
        let a = uuid();
        let nonce = hosted.launch(&a);
        let reader = hosted.pane(&nonce, |e| e.agent_session_id = Some(a.clone()));
        let attached = hosted.launched(&nonce, &a, &reader);
        let waiting = HostedSourceAttach::Published {
            bound: false,
            agent_agrees: Some(false),
        };
        assert_eq!(attached, waiting);
        assert_eq!(hosted.row().0, Some(HostedState::Pending));
        let latest = hosted.log().pop().unwrap();
        assert!(
            matches!(latest.new, BindingTarget::Pending { .. }),
            "{latest:?}"
        );
    }
    {
        let hosted = &mut Hosted::new("resume");
        let a = uuid();
        let transcript = hosted.ingress.transcript(&a);
        let older = hosted.launch(&a);
        let reader = hosted.pane(&older, |_| {});
        assert!(matches!(
            hosted.launched(&older, &a, &reader),
            HostedSourceAttach::Published { bound: true, .. }
        ));
        hosted.retire();
        let lines = hosted.log().len();
        let nonce = hosted.launch(&a);
        let reader = hosted.pane(&nonce, |_| {});
        let attached = hosted.launched(&nonce, &a, &reader);
        assert!(
            matches!(attached, HostedSourceAttach::Published { bound: false, .. }),
            "{attached:?}"
        );
        assert_eq!(hosted.row().0, Some(HostedState::Pending));
        assert_eq!(
            hosted.log().len(),
            lines,
            "the same source logs nothing new"
        );
        assert_eq!(
            hosted.bound().unwrap().output_path,
            transcript.display().to_string()
        );
    }
    {
        let hosted = &mut Hosted::new("refused");
        let a = uuid();
        let nonce = hosted.launch(&a);
        hosted.ingress.transcript(&a);
        let lines = hosted.log().len();
        for (attach_nonce, change, verdict) in [
            (
                "another-launch",
                (|_: &mut HostedPaneEvidence| {}) as fn(&mut HostedPaneEvidence),
                HostReconcile::Pending(Match),
            ),
            (
                nonce.as_str(),
                |e| e.root.as_mut().unwrap().pid += 9,
                HostReconcile::Pending(Mismatch(HostedMismatch::RootReplaced)),
            ),
        ] {
            let reader = hosted.pane(&nonce, change);
            let attached = hosted.launched(attach_nonce, &a, &reader);
            assert_eq!(attached, HostedSourceAttach::Refused(verdict));
            assert_eq!(hosted.bound(), None, "{attach_nonce}");
            assert_eq!(hosted.log().len(), lines, "{attach_nonce}");
            assert_eq!(hosted.row().0, Some(HostedState::Pending));
        }
    }
    {
        let hosted = &mut Hosted::new("append");
        let (a, old) = (uuid(), uuid());
        let nonce = hosted.launch(&a);
        let old_path = hosted.ingress.transcript(&old);
        crate::services::tui_prompt_dedupe::register_tmux_channel(hosted.logical(), hosted.channel);
        register_tmux_runtime_binding(
            hosted.logical(),
            crate::services::claude_tui::hook_server::observation_ingress::tests::claude(
                &old_path, &old,
            ),
        );
        assert_eq!(
            hosted.log().last().unwrap().execution_nonce.as_deref(),
            Some(nonce.as_str())
        );
        hosted.ingress.transcript(&a);
        let reader = hosted.pane(&nonce, |_| {});
        APPEND_FAULT.with(|fault| fault.set(Some("write")));
        let attached = hosted.launched(&nonce, &a, &reader);
        APPEND_FAULT.with(|fault| fault.set(None));
        assert_eq!(attached, HostedSourceAttach::NotPublished);
        assert_eq!(hosted.row().0, Some(HostedState::Pending));
        assert_eq!(
            hosted.bound().unwrap().output_path,
            old_path.display().to_string()
        );
    }
}

#[test]
fn restart_publish_requires_the_same_peer_source_and_nonce_at_effect_pg() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Reading<'a> {
        pane: &'a Pane,
        peer_swaps: bool,
        refusal: Option<usize>,
        current: bool,
        restorable: bool,
        scopes: AtomicUsize,
        reads: AtomicUsize,
        after_first: &'a (dyn Fn() + Sync),
    }
    impl HostedExecutionReader for Reading<'_> {
        fn endpoint(&self) -> Option<&HostedEndpointId> {
            self.pane.endpoint()
        }

        fn read_pane(&self, id: &str) -> HostedPaneReading {
            self.pane.read_pane(id)
        }

        fn read_pane_with_peer(&self, id: &str) -> (HostedPaneReading, Option<ServerWitness>) {
            let count = self.reads.fetch_add(1, Ordering::SeqCst);
            if self.refusal == Some(count) {
                return (HostedPaneReading::Missing, None);
            }
            if count == 1 {
                (self.after_first)();
            }
            let witness = if self.peer_swaps && count != 0 { 2 } else { 1 };
            (self.read_pane(id), Some(ServerWitness::for_test(witness)))
        }

        fn reconnect_scope_is_current(&self) -> bool {
            let observed = self.scopes.fetch_add(1, Ordering::SeqCst);
            self.current && (observed == 0 || self.restorable)
        }
    }

    for fault in [
        "peer",
        "refuse-first",
        "refuse-second",
        "generation",
        "route",
        "successor",
        "source",
        "closing",
        "own-clear",
        "clear-route",
        "exact",
    ] {
        let hosted = &mut Hosted::new(fault);
        let session = uuid();
        let transcript = hosted.ingress.transcript(&session);
        let nonce = hosted.launch(&session);
        let pane = hosted.pane(&nonce, |_| {});
        assert!(matches!(
            hosted.launched(&nonce, &session, &pane),
            HostedSourceAttach::Published { bound: true, .. }
        ));
        if matches!(fault, "own-clear" | "clear-route") {
            use binding_events::{BindingCause, CauseSource, HookSignal, Proposal};
            let cleared = uuid();
            let absent = transcript.with_file_name(format!("{cleared}.jsonl"));
            let path = absent.to_str().unwrap();
            let hook = HookSignal::from_payload_for_test(
                "session_start",
                &json!({
                    "source": "clear", "session_id": cleared, "transcript_path": path,
                }),
            );
            let proposal = Proposal {
                channel_id: hosted.channel,
                provider: "claude",
                tmux_session: hosted.logical(),
                session_id: Some(&cleared),
                path,
                replaced: None,
                cause: CauseSource::Hook(BindingCause::Clear),
                hook: Some(&hook),
            };
            with_tmux_source_authority(hosted.logical(), |_| {
                binding_events::record_pending(&proposal).unwrap();
            });
            assert!(
                crate::services::claude::hosted_turn::awaited_clear(
                    hosted.channel,
                    hosted.logical(),
                    &nonce
                )
                .is_some()
            );
        }
        let previous = hosted.log();
        let HostedLookup::Found(row) = hosted.rt.block_on(load(&hosted.pool, &hosted.owner)) else {
            panic!("canonical Bound row");
        };
        dedupe::reset_state_for_tests();
        dedupe::release_hosted_execution(hosted.logical(), &nonce);
        let logical = hosted.logical().to_owned();
        let after_first = || match fault {
            "successor" => dedupe::admit_hosted_execution(&logical, "successor"),
            "source" => {
                std::fs::rename(&transcript, transcript.with_extension("original")).unwrap();
                std::fs::write(&transcript, "{}\n").unwrap();
            }
            "closing" => session_host::shut_execution_for_test(&nonce),
            _ => {}
        };
        let refusal = match fault {
            "refuse-first" => Some(0),
            "refuse-second" => Some(1),
            _ => None,
        };
        if refusal.is_some() {
            dedupe::admit_hosted_execution(&logical, &nonce);
        }
        let reader = Reading {
            pane: &pane,
            refusal,
            peer_swaps: fault == "peer",
            current: fault != "generation" && refusal.is_none(),
            restorable: !matches!(fault, "route" | "clear-route"),
            scopes: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
            after_first: &after_first,
        };
        let attached = hosted.rt.block_on(attach_restarted_hosted_source(
            &hosted.pool,
            &row,
            hosted.channel,
            &reader,
        ));
        assert_eq!(
            reader.reads.load(Ordering::SeqCst),
            if refusal == Some(0) { 1 } else { 2 }
        );
        assert_eq!(
            hosted.log(),
            previous,
            "{fault} cannot append a different source"
        );
        if refusal.is_some() {
            assert_eq!(
                attached,
                HostedSourceAttach::Refused(HostReconcile::Missing)
            );
            assert_eq!(dedupe::hosted_listing(&logical), Some((nonce, false)));
        } else if fault == "exact" {
            assert!(matches!(
                attached,
                HostedSourceAttach::Published { bound: true, .. }
            ));
            assert!(dedupe::admitted_hosted_source_at(
                hosted.channel,
                &logical,
                &nonce
            ));
        } else if fault == "own-clear" {
            assert_eq!(attached, HostedSourceAttach::AwaitingClear);
            assert!(
                hosted.bound().is_none(),
                "a clear can admit its own nonce without republishing the old source"
            );
            assert_eq!(dedupe::hosted_listing(&logical), Some((nonce, true)));
        } else if matches!(fault, "route" | "clear-route") {
            assert_eq!(attached, HostedSourceAttach::NotPublished, "{fault}");
            assert!(hosted.bound().is_none(), "{fault}");
            assert!(
                !dedupe::admitted_hosted_source_at(hosted.channel, &logical, &nonce),
                "{fault}"
            );
            assert_eq!(
                dedupe::hosted_listing(&logical),
                Some((nonce, false)),
                "{fault}"
            );
        } else {
            let expected = if fault == "source" {
                HostedSourceAttach::SourceUnproven
            } else {
                HostedSourceAttach::NotPublished
            };
            assert_eq!(attached, expected, "{fault}");
            assert!(hosted.bound().is_none(), "{fault}");
            let listing = match fault {
                "successor" => Some(("successor".into(), true)),
                "source" => Some((nonce, false)),
                _ => None,
            };
            assert_eq!(dedupe::hosted_listing(&logical), listing);
        }
    }
}

#[test]
fn a_hosted_launch_then_a_writer_stop_posts_each_result_once_from_the_store_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::writer::actor::POLL_INTERVAL;
    use crate::services::tui_o::writer::host::{HostParts, Readiness, start};
    let hosted = &mut Hosted::new("o-resume");
    let (channel, logical) = (hosted.channel, hosted.logical().to_owned());
    let baseline = uuid();
    let baseline_path = hosted.ingress.path(&baseline);
    std::fs::write(&baseline_path, b"").unwrap();
    dedupe::register_tmux_channel(&logical, channel);
    dedupe::register_tmux_runtime_binding(
        &logical,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: baseline_path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(baseline),
            last_offset: 0,
            relay_last_offset: None,
        },
    );

    let runtime_root = crate::config::runtime_root().unwrap();
    let _selected =
        crate::services::tui_o::cutover::test_override::force_candidates(&[(channel, ClaudeTui)]);
    let gate = Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
    gate.acquired();
    let posts = Arc::new(Posts::default());
    let writer = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let polls = |count: u32| {
        writer.block_on(async { tokio::time::sleep(POLL_INTERVAL * count).await });
    };
    let host = || {
        let io = Arc::new(BindingLogHost {
            posts: Arc::clone(&posts),
            alarms: Default::default(),
        });
        let parts = || HostParts {
            io: Arc::clone(&io),
            runtime_root: Some(runtime_root.clone()),
            gate: Arc::clone(&gate),
            readiness: Arc::new(Readiness::default()),
        };
        let tasks = writer.block_on(async { start(ShadowProvider::Claude, true, parts) });
        (io, tasks)
    };
    let halted = |io: &BindingLogHost| {
        let raised = io.alarms.0.lock().unwrap();
        let halted = raised.iter().filter(|(_, alarm)| {
            matches!(
                alarm,
                crate::services::tui_o::writer::WriterAlarm::Halted { .. }
            )
        });
        halted.cloned().collect::<Vec<_>>()
    };
    let (io, tasks) = host();
    polls(3);
    assert_eq!(halted(&io), []);
    let _launch_gate = crate::services::hosted_launch::force_writer_accepts(Some(true));
    assert!(
        crate::services::hosted_launch::o_writer_ready(channel, RuntimeHandoffKind::ClaudeTui),
        "O owns the channel on a seeded store: {:?}",
        io.alarms.0.lock().unwrap()
    );

    let a = uuid();
    let transcript = hosted.ingress.transcript(&a);
    let nonce = hosted.launch(&a);
    let reader = hosted.pane(&nonce, |_| {});
    let attached = hosted.launched(&nonce, &a, &reader);
    assert!(
        matches!(attached, HostedSourceAttach::Published { bound: true, .. }),
        "{attached:?}"
    );
    let result = |id: &str, text: &str| {
        let row = json!({
            "type": "assistant", "uuid": format!("u-{id}"), "apiBlockIndex": 0,
            "message": {"id": id, "content": [{"type": "text", "text": text}]},
        });
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, format!("{row}\n").as_bytes()).unwrap();
    };
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    idle_polls_leave_the_hosted_source(hosted, &shared);
    polls(3);
    result("m1", "posted before the stop");
    idle_polls_leave_the_hosted_source(hosted, &shared);
    polls(3);
    idle_polls_leave_the_hosted_source(hosted, &shared);
    polls(3);
    assert_eq!(
        posts.to(channel),
        ["posted before the stop"],
        "{:?}",
        io.alarms.0.lock().unwrap()
    );
    result("m2", "recorded at the stop");
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
    polls(2);
    let store = runtime_root.join("o_store").join(channel.to_string());
    let written = std::fs::read(store.join("init")).unwrap();

    let (io, tasks) = host();
    polls(6);
    assert_eq!(halted(&io), []);
    assert_eq!(
        std::fs::read(store.join("init")).unwrap(),
        written,
        "the restart takes the store back rather than starting another"
    );
    assert_eq!(
        posts.to(channel),
        ["posted before the stop", "recorded at the stop"]
    );
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
    polls(2);
}

fn idle_polls_leave_the_hosted_source(
    hosted: &Hosted,
    shared: &Arc<crate::services::chat::SharedData>,
) {
    use super::super::source_tick::{claude_source_phase, codex_source_phase};
    let _hosts =
        crate::config::session_hosts::force_for_test(None, &[(hosted.channel, "test-node")]);
    let bound = hosted.bound();
    let provenance = hosted.log();
    for _ in 0..3 {
        hosted.rt.block_on(async {
            if hosted.owner.provider == ProviderKind::Codex.as_str() {
                let mut next = tokio::time::Instant::now() + std::time::Duration::from_secs(3600);
                codex_source_phase(shared, &mut next).await;
            } else {
                claude_source_phase(shared, &mut Default::default()).await;
            }
        });
        assert_eq!(hosted.bound(), bound);
        assert_eq!(hosted.log(), provenance);
    }
}

fn attach_codex(hosted: &mut Hosted, session: &str) -> (String, SourceId, Pane) {
    let nonce = hosted.launch(session);
    bind_codex(hosted, session, nonce)
}

fn bind_codex(hosted: &Hosted, session: &str, nonce: String) -> (String, SourceId, Pane) {
    let rollout = hosted.ingress.path(session);
    std::fs::write(&rollout, b"").unwrap();
    let (channel, logical) = (hosted.channel, hosted.logical().to_owned());
    dedupe::register_tmux_channel(&logical, channel);
    register_tmux_runtime_binding(
        &logical,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::CodexTui,
            output_path: rollout.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(session.to_owned()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    let latest = hosted.log().pop().unwrap();
    assert_eq!(latest.execution_nonce.as_deref(), Some(nonce.as_str()));
    let source = source_of(&latest).unwrap().clone();
    let reader = hosted.pane(&nonce, |_| {});
    let attached = hosted.rt.block_on(attach_launched_codex_hosted_source(
        &hosted.pool,
        &hosted.owner,
        channel,
        &nonce,
        &source,
        &reader,
    ));
    assert!(
        matches!(attached, HostedSourceAttach::Published { bound: true, .. }),
        "{attached:?}"
    );
    (nonce, source, reader)
}

#[test]
fn codex_restart_resolves_a_late_rollout_on_the_source_tick_pg() {
    use super::super::hook_observer::hook_observation_target;
    use crate::services::chat::recovery::session_reader::reconnect_unless_pending;
    use crate::services::claude_tui::hook_server::HookEvent;
    use dedupe::binding_context::{self, CapturedContext, HookBindingEnvelope};
    for bound in [false, true] {
        let runtime = || {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
        };
        let mut hosted = Hosted::with_provider("pending-tick", runtime(), &ProviderKind::Codex);
        let root = hosted.ingress.path("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let session = uuid();
        let initial = if bound { uuid() } else { session.clone() };
        let nonce = hosted.launch_with_root(&initial, Some(root.clone()));
        let logical = hosted.logical();
        if bound {
            bind_codex(&hosted, &initial, nonce.clone());
        } else {
            dedupe::register_codex_hosted_placeholder(logical, hosted.channel);
        }
        let path = root.join(format!("rollout-2026-11-13T10-00-00-{session}.jsonl"));
        let hook = binding_events::HookSignal {
            event: "session_start".into(),
            source: Some(if bound { "clear" } else { "startup" }.into()),
            transcript_path: Some(path.display().to_string()),
            received_at: chrono::Utc::now(),
            published_at: None,
        };
        let context = binding_context::execution_context("codex", &nonce).unwrap();
        let envelope = HookBindingEnvelope {
            context: CapturedContext::Captured(context.into()),
            observed: Default::default(),
        };
        dedupe::observe_codex_hosted_hook(&session, &hook, Some(&envelope)).unwrap();
        let pending = hosted.log().pop().unwrap();
        assert!(matches!(pending.new, BindingTarget::Pending { .. }));
        let HostedLookup::Found(row) = hosted.rt.block_on(load(&hosted.pool, &hosted.owner)) else {
            panic!("missing launch")
        };
        let HostedRecord::Known(record) = &row.record else {
            panic!("missing execution")
        };
        dedupe::release_hosted_execution(logical, &nonce);
        dedupe::reset_state_for_tests();
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
        if bound {
            hosted.rt.block_on(attach_restarted_hosted_source(
                &hosted.pool,
                &row,
                hosted.channel,
                &hosted.pane(&nonce, |_| {}),
            ));
        } else {
            reconnect_unless_pending(hosted.rt.handle(), &hosted.pool, record, &shared, &row);
        }
        let header = json!({"type":"session_meta","payload":{
            "id":session,"source":"cli","cwd":root,"originator":"codex_cli_rs"}});
        std::fs::write(&path, format!("{header}\n")).unwrap();
        let log = binding_events::test_root();
        let tick = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(move || binding_events::set_test_root(log.as_deref()))
            .build()
            .unwrap();
        tick.block_on(super::super::source_tick::codex_source_phase(
            &shared,
            &mut tokio::time::Instant::now(),
        ));
        assert!(
            matches!(hosted.log().pop().unwrap().new,
            BindingTarget::Resolved { pending_seq, source }
            if pending_seq == pending.seq && source.session_id == session),
            "bound={bound}"
        );
        assert_eq!(hosted.bound().unwrap().session_id, Some(session.clone()));
        let typed = HookEvent {
            provider: "codex".into(),
            session_id: session,
            ..Default::default()
        };
        assert_eq!(
            hook_observation_target(&typed)
                .and_then(|session| dedupe::owner_channel_for_tmux_session(&session)),
            Some(hosted.channel),
            "typed input finds its thread, bound={bound}"
        );
        dedupe::release_hosted_execution(logical, &nonce);
    }
}

impl Hosted {
    fn exit_first_turn(&self, nonce: &str) -> HostedRecord {
        self.rt.block_on(async {
            let HostedLookup::Found(row) = load(&self.pool, &self.owner).await else {
                panic!("canonical row");
            };
            assert_eq!(
                retire_pg(&self.pool, &row, &self.owner, nonce).await,
                Ok(HostedCasOutcome::Written)
            );
            let HostedLookup::Found(retired) = load(&self.pool, &self.owner).await else {
                panic!("retired row");
            };
            retired.record
        })
    }

    fn saved_session(&self) -> Option<String> {
        let provider = self.owner.provider.as_str();
        let key = format!(
            "{provider}/{}/test-node:{}",
            self.owner.discord_token_hash, self.owner.logical_key
        );
        let ids = self
            .rt
            .block_on(load_provider_session_ids_pg(
                &self.pool,
                &key,
                Some(provider),
            ))
            .unwrap()
            .unwrap();
        selected_provider_session(Some(provider), &ids, None).map(str::to_owned)
    }
}

#[test]
fn a_codex_first_turn_exit_keeps_its_session_for_the_next_message_pg() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let hosted = &mut Hosted::with_provider("first-turn-exit-codex", rt, &ProviderKind::Codex);
    let session = uuid();
    let (nonce, ..) = attach_codex(hosted, &session);
    hosted.exit_first_turn(&nonce);
    assert_eq!(hosted.saved_session(), Some(session));
}

impl Hosted {
    fn clear_snapshot(
        &self,
        nonce: &str,
    ) -> crate::db::dispatched_sessions::rotation_selector::SelectorSnapshot {
        use crate::db::dispatched_sessions::rotation_selector::capture_selector_pg;
        self.rt.block_on(async {
            let HostedLookup::Found(row) = load(&self.pool, &self.owner).await else {
                panic!("canonical row");
            };
            capture_selector_pg(
                &self.pool,
                row.session_id(),
                "claude",
                &self.owner.discord_token_hash,
                CHANNEL,
                Some((nonce, None)),
            )
            .await
            .unwrap()
            .unwrap()
        })
    }

    fn select(&self, session: &str) {
        self.rt.block_on(async {
            sqlx::query(
                "UPDATE sessions SET claude_session_id = $2, raw_provider_session_id = $2
                 WHERE channel_id = $1",
            )
            .bind(CHANNEL)
            .bind(session)
            .execute(&self.pool)
            .await
            .unwrap();
        });
    }
}

#[test]
fn a_clear_captured_before_the_launch_bound_clears_only_its_own_session_pg() {
    use crate::db::dispatched_sessions::rotation_selector::{SelectorClear, clear_selector_pg};
    let hosted = &mut Hosted::new("clear-across-bind");
    let session = uuid();
    let nonce = hosted.launch(&session);
    let mut snapshot = hosted.clear_snapshot(&nonce);
    hosted.ingress.transcript(&session);
    let reader = hosted.pane(&nonce, |_| {});
    assert!(matches!(
        hosted.launched(&nonce, &session, &reader),
        HostedSourceAttach::Published { bound: true, .. }
    ));
    let bound = crate::services::tui_o::writer::physical_end::bound(
        &ProviderKind::Claude,
        hosted.channel,
        hosted.logical(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(bound.nonce(), nonce);
    snapshot.bind(bound.session_id());
    let other = uuid();
    hosted.select(&other);
    let clear = || {
        hosted.rt.block_on(clear_selector_pg(
            &hosted.pool,
            &snapshot,
            uuid::Uuid::new_v4(),
        ))
    };
    assert_eq!(clear(), Ok(SelectorClear::Changed));
    assert_eq!(hosted.saved_session(), Some(other));
    hosted.select(&session);
    assert_eq!(clear(), Ok(SelectorClear::Cleared));
    assert_eq!(hosted.saved_session(), None);
}

#[test]
fn a_launch_bound_after_its_clear_never_brings_the_session_back_pg() {
    use crate::db::dispatched_sessions::rotation_selector::{SelectorClear, clear_selector_pg};
    let hosted = &mut Hosted::new("clear-before-bind");
    let session = uuid();
    let nonce = hosted.launch(&session);
    let snapshot = hosted.clear_snapshot(&nonce);
    let cleared = hosted.rt.block_on(clear_selector_pg(
        &hosted.pool,
        &snapshot,
        uuid::Uuid::new_v4(),
    ));
    assert_eq!(cleared, Ok(SelectorClear::Cleared));
    hosted.ingress.transcript(&session);
    let reader = hosted.pane(&nonce, |_| {});
    hosted.launched(&nonce, &session, &reader);
    assert_eq!(hosted.saved_session(), None);
}

#[test]
fn a_codex_idle_poll_reads_the_admitted_hosted_source_as_no_drift_pg() {
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::writer::actor::POLL_INTERVAL;
    use crate::services::tui_o::writer::host::{HostParts, Readiness, start};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let hosted = &mut Hosted::with_provider("idle-poll-codex", rt, &ProviderKind::Codex);
    let (channel, logical) = (hosted.channel, hosted.logical().to_owned());
    let (nonce, source, reader) = attach_codex(hosted, &uuid());
    let latest = hosted.log().last().unwrap().clone();

    let expected = hosted
        .bound()
        .expect("the launch published its Codex source");
    let HostedLookup::Found(row) = hosted.rt.block_on(load(&hosted.pool, &hosted.owner)) else {
        panic!("canonical Codex row");
    };
    dedupe::release_hosted_execution(&logical, &nonce);
    dedupe::reset_state_for_tests();
    assert_eq!(hosted.bound(), None);
    let restored = hosted.rt.block_on(attach_restarted_hosted_source(
        &hosted.pool,
        &row,
        channel,
        &reader,
    ));
    assert!(matches!(
        restored,
        HostedSourceAttach::Published { bound: true, .. }
    ));
    let actual = hosted
        .bound()
        .expect("the restart restored the same Codex source");
    assert_eq!(
        (actual.session_id, actual.output_path, actual.last_offset),
        (
            expected.session_id,
            expected.output_path,
            expected.last_offset
        )
    );
    assert_eq!(hosted.log().last(), Some(&latest));

    let _selected = crate::services::tui_o::cutover::test_override::force_candidates(&[(
        channel,
        RuntimeHandoffKind::CodexTui,
    )]);
    let gate = Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
    gate.acquired();
    let io = Arc::new(BindingLogHost::default());
    let writer = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let polls = |count: u32| {
        writer.block_on(async { tokio::time::sleep(POLL_INTERVAL * count).await });
    };
    let parts = || HostParts {
        io: Arc::clone(&io),
        runtime_root: crate::config::runtime_root(),
        gate: Arc::clone(&gate),
        readiness: Arc::new(Readiness::default()),
    };
    let tasks = writer.block_on(async { start(ShadowProvider::Codex, true, parts) });
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    idle_polls_leave_the_hosted_source(hosted, &shared);
    polls(3);
    let at = chrono::Utc::now().to_rfc3339();
    let turn = [
        json!({"type": "event_msg", "timestamp": at,
            "payload": {"type": "task_started", "turn_id": "t1"}}),
        json!({"type": "response_item", "timestamp": at, "payload": {"type": "message",
            "role": "assistant", "id": "m1",
            "content": [{"type": "output_text", "text": "codex answer"}]}}),
        json!({"type": "event_msg", "timestamp": at,
            "payload": {"type": "task_complete", "turn_id": "t1"}}),
    ];
    let rows: String = turn.iter().map(|row| format!("{row}\n")).collect();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&source.path)
        .unwrap();
    std::io::Write::write_all(&mut file, rows.as_bytes()).unwrap();
    for _ in 0..2 {
        idle_polls_leave_the_hosted_source(hosted, &shared);
        polls(3);
    }
    let alarms = io.alarms.0.lock().unwrap().clone();
    let halted = alarms.iter().filter(|(_, alarm)| {
        matches!(
            alarm,
            crate::services::tui_o::writer::WriterAlarm::Halted { .. }
        )
    });
    assert_eq!(halted.count(), 0, "{alarms:?}");
    let posted = io.posts.to(channel);
    assert_eq!(posted.len(), 2, "{posted:?}");
    assert_eq!(posted[0], "codex answer");
    crate::services::turn_summary_line::assert_completed_footer(&posted[1]);
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
    polls(2);
}
