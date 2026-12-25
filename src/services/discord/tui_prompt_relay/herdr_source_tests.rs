//! Herdr source attach: launch and restart through the real launch, reconcile and hook receiver.
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use adk_engine::services::session_selector_validity::selected_provider_session;

use super::*;
use crate::db::dispatched_sessions::hosted_execution::test_support::{expected, owner};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedExecution, HostedLocation, HostedState, retire_pg,
};
use crate::db::dispatched_sessions::load_provider_session_ids_pg;
use crate::domain::provider_auth_profile::ProviderAuthOverlay;
use crate::services::claude::herdr_turn::{
    AttachRequest, ChildExecution, HerdrTurn, HerdrTurnPorts, launched_source_for_test,
};
use crate::services::claude_tui::hook_server::HookEvent;
use crate::services::claude_tui::hook_server::observation_ingress::tests::{Ingress, events, uuid};
use crate::services::claude_tui::transcript_tail::claude_transcript_path;
use crate::services::herdr_launch::{
    EvidenceProbe, HerdrCreateOutcome, HerdrLaunch, HerdrLaunchCommand, HerdrLaunchEndpoint,
    HerdrLaunchHost, HerdrLaunchOutcome, OwnerPort, launch_herdr_session,
    unset_herdr_env_before_exec,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::HerdrMismatch;
use crate::services::session_host::HerdrPaneEvidence;
use crate::services::session_host::{EvidenceGap, ServerWitness};
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::store::spool::Cursor;
use crate::services::tui_o::writer::host::test_io::{BindingLogHost, Posts};
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use crate::services::tui_prompt_dedupe::binding_events::{APPEND_FAULT, BindingEvent};
use crate::services::tui_prompt_dedupe::{
    register_tmux_runtime_binding, runtime_binding_for_tmux_session,
};
use HerdrExecutionMatch::{Match, Mismatch};

const CHANNEL: &str = "900000000084795001";
const PANE: &str = "pane-7";

/// The launch's Herdr side: E7 off, one created pane, its root and provider processes.
struct Launcher {
    fixture_grants: crate::services::herdr_launch::policy::fixture::Grants,
    pane_id: &'static str,
    evidence: ExpectedExecution,
}

impl HerdrLaunchHost for Launcher {
    fn create_permit<'a>(
        &'a self,
        endpoint: &'a HerdrLaunchEndpoint,
    ) -> crate::services::herdr_launch::policy::PermitFuture<'a> {
        crate::services::herdr_launch::policy::fixture::permit(endpoint, 1)
    }
    fn current_witness(&self, endpoint: &HerdrLaunchEndpoint) -> Result<ServerWitness, String> {
        Ok(crate::services::herdr_launch::policy::fixture::witness(
            endpoint, 1,
        ))
    }
    fn grants(&self) -> &dyn crate::services::herdr_launch::policy::LaunchGrantStore {
        &self.fixture_grants
    }

    fn create_user_default(
        &self,
        _request: &crate::services::herdr_launch::policy::UserDefaultCreateRequest,
    ) -> HerdrCreateOutcome {
        HerdrCreateOutcome::Created {
            pane_id: self.pane_id.into(),
        }
    }

    fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        let mut evidence = self.evidence.clone();
        evidence.binding_nonce = probe.execution_nonce.clone();
        Ok(evidence)
    }
}

/// One exact pane as the restart reader sees it.
pub(crate) struct Pane {
    id: &'static str,
    endpoint: Option<HerdrEndpointId>,
    reading: HerdrPaneReading,
}

impl HerdrExecutionReader for Pane {
    fn endpoint(&self) -> Option<&HerdrEndpointId> {
        self.endpoint.as_ref()
    }

    fn read_pane(&self, pane_id: &str) -> HerdrPaneReading {
        assert_eq!(pane_id, self.id, "only the stored pane is read");
        let ported = crate::services::session_host::recover_in_effect();
        assert!(ported, "the pane is read only through the recover port");
        self.reading.clone()
    }

    fn read_pane_with_peer(&self, pane: &str) -> (HerdrPaneReading, Option<ServerWitness>) {
        (self.read_pane(pane), Some(ServerWitness::for_test(1)))
    }

    fn reconnect_scope_is_current(&self) -> bool {
        true
    }
}

/// A Claude channel's canonical row, its scratch binding log and transcripts, and the receiver.
pub(crate) struct Herdr {
    pub(crate) ingress: Ingress,
    pub(crate) rt: tokio::runtime::Runtime,
    db: Option<crate::db::test_postgres_db::TestPostgresDb>,
    pub(crate) pool: PgPool,
    pub(crate) owner: HostedOwner,
    pub(crate) channel: u64,
    location: Option<HostedLocation>,
    _root: crate::config::TestRuntimeRootGuard,
}

impl Herdr {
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
        // The root guard takes the shared env lock before the receiver takes the dedupe lock.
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
            _root: root,
        }
    }

    fn logical(&self) -> &str {
        &self.owner.logical_key
    }

    /// Launches `session` through the production Herdr launch, with the Claude TUI's own
    /// settings and script preparation; returns the execution nonce.
    pub(crate) fn launch(&mut self, session: &str) -> String {
        self.launch_with_root(session, None)
    }

    fn launch_with_root(&mut self, session: &str, root: Option<PathBuf>) -> String {
        let mut evidence = expected("unused", 100);
        evidence.binding_provider.clone_from(&self.owner.provider);
        self.launch_on(
            session,
            HerdrLaunchEndpoint {
                execution_node: "test-node".into(),
                config_key: "herdr.default".into(),
                socket_addr: "/adk/herdr.sock".into(),
                herdr_session: "agentdesk".into(),
            },
            Launcher {
                fixture_grants: Default::default(),
                pane_id: PANE,
                evidence,
            },
            root,
        )
    }

    fn launch_on(
        &mut self,
        session: &str,
        endpoint: HerdrLaunchEndpoint,
        launcher: Launcher,
        provider_root: Option<PathBuf>,
    ) -> String {
        // The launch refuses a cwd that is not an existing directory before Pending.
        let dir = self.ingress.path("cwd").with_extension("");
        std::fs::create_dir_all(&dir).unwrap();
        let prepare = |prepared: &PreparedIncarnation| -> Result<HerdrLaunchCommand, String> {
            if self.owner.provider == ProviderKind::Codex.as_str() {
                return Ok(HerdrLaunchCommand {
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
                session_id: session.to_owned(),
                system_prompt: None,
                model: None,
                resume: false,
            };
            let files = crate::services::claude_tui::session::prepare_claude_tui_launch(&config)?;
            let script = std::fs::read_to_string(&files.launch_script_path).unwrap();
            assert!(unset_herdr_env_before_exec(&script).is_ok());
            Ok(HerdrLaunchCommand {
                cwd: dir.clone(),
                command: format!("bash {}", files.launch_script_path.display()),
            })
        };
        let launch = HerdrLaunch {
            child: None,
            endpoint: Some(endpoint),
            owner: self.owner.clone(),
            channel_id: Some(self.channel),
            expected_native_session_id: Some(session.to_owned()),
            resume: false,
            provider_root,
            resume_start: None,
        };
        let host: Arc<dyn HerdrLaunchHost> = Arc::new(launcher);
        let outcome = self
            .rt
            .block_on(launch_herdr_session(&self.pool, launch, prepare, host));
        let Ok(HerdrLaunchOutcome::Launched {
            execution_nonce,
            location,
            evidence: Ok(()),
        }) = outcome
        else {
            panic!("{outcome:?}");
        };
        self.location = Some(location);
        execution_nonce
    }

    /// The launched pane still running execution `nonce`, edited by `change`.
    pub(crate) fn pane(&self, nonce: &str, change: impl FnOnce(&mut HerdrPaneEvidence)) -> Pane {
        let stamps = expected("unused", 100);
        let mut evidence = HerdrPaneEvidence {
            binding_nonce: Some(nonce.to_owned()),
            root: Some(stamps.root),
            provider_process: Some(stamps.provider_process),
            agent_session_id: None,
        };
        change(&mut evidence);
        let location = self.location.as_ref().unwrap();
        Pane {
            id: PANE,
            endpoint: Some(HerdrEndpointId::of(location)),
            reading: HerdrPaneReading::Present(evidence),
        }
    }

    pub(crate) fn launched(&self, nonce: &str, session: &str, reader: &Pane) -> HerdrSourceAttach {
        let transcript = self.ingress.path(session);
        let (pool, owner, channel) = (&self.pool, &self.owner, self.channel);
        self.rt.block_on(attach_launched_herdr_source(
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

    /// Clears the row's hosted execution so the channel can launch again.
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

impl Drop for Herdr {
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

// Launch attach registers only its own matched Pending execution, logs before it publishes, and
// turns the row Bound only once the log names this execution's source.
#[test]
fn herdr_launch_attach_logs_before_it_publishes_and_binds_only_on_its_own_source_pg() {
    {
        // Fresh transcript: one Source of this execution with the file's own identity, then Bound.
        let herdr = &mut Herdr::new("fresh");
        assert!(herdr.owner.channel_id.starts_with("900000000084"));
        assert_eq!(herdr.owner.channel_id, herdr.channel.to_string());
        let a = uuid();
        let nonce = herdr.launch(&a);
        let transcript = herdr.ingress.transcript(&a);
        let reader = herdr.pane(&nonce, |e| e.agent_session_id = Some(a.clone()));
        let attached = herdr.launched(&nonce, &a, &reader);
        let published = HerdrSourceAttach::Published {
            bound: true,
            agent_agrees: Some(true),
        };
        assert_eq!(attached, published);
        assert_eq!(herdr.row().0, Some(HostedState::Bound));
        let log = herdr.log();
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
            herdr.bound().unwrap().output_path,
            transcript.display().to_string()
        );
        drop(reader);
    }
    {
        let herdr = &mut Herdr::new("foreign-first");
        let session = uuid();
        let nonce = herdr.launch(&session);
        std::fs::write(
            herdr.ingress.path(&session),
            format!("{}\n", json!({"type": "mode", "sessionId": uuid()})),
        )
        .unwrap();
        let reader = herdr.pane(&nonce, |_| {});
        let attached = herdr.launched(&nonce, &session, &reader);
        assert_eq!(herdr.saved_session(), None, "{attached:?}");
        assert_eq!(herdr.row().0, Some(HostedState::Pending));
    }
    {
        // Cold start: the transcript is not written yet, so the log holds a Pending and the row stays
        // Pending even though Herdr reports the launched session.
        let herdr = &mut Herdr::new("cold");
        let a = uuid();
        let nonce = herdr.launch(&a);
        let reader = herdr.pane(&nonce, |e| e.agent_session_id = Some(a.clone()));
        let attached = herdr.launched(&nonce, &a, &reader);
        let waiting = HerdrSourceAttach::Published {
            bound: false,
            agent_agrees: Some(false),
        };
        assert_eq!(attached, waiting);
        assert_eq!(herdr.row().0, Some(HostedState::Pending));
        let latest = herdr.log().pop().unwrap();
        assert!(
            matches!(latest.new, BindingTarget::Pending { .. }),
            "{latest:?}"
        );
    }
    {
        // Resume of a source an older execution already logged: no record of this execution exists,
        // so the row stays Pending instead of reading the old record as this launch's baseline.
        let herdr = &mut Herdr::new("resume");
        let a = uuid();
        let transcript = herdr.ingress.transcript(&a);
        let older = herdr.launch(&a);
        let reader = herdr.pane(&older, |_| {});
        assert!(matches!(
            herdr.launched(&older, &a, &reader),
            HerdrSourceAttach::Published { bound: true, .. }
        ));
        herdr.retire();
        let lines = herdr.log().len();
        let nonce = herdr.launch(&a);
        let reader = herdr.pane(&nonce, |_| {});
        let attached = herdr.launched(&nonce, &a, &reader);
        assert!(
            matches!(attached, HerdrSourceAttach::Published { bound: false, .. }),
            "{attached:?}"
        );
        assert_eq!(herdr.row().0, Some(HostedState::Pending));
        assert_eq!(herdr.log().len(), lines, "the same source logs nothing new");
        assert_eq!(
            herdr.bound().unwrap().output_path,
            transcript.display().to_string()
        );
    }
    {
        // Another launch's nonce or a replaced root: refused before any registration.
        let herdr = &mut Herdr::new("refused");
        let a = uuid();
        let nonce = herdr.launch(&a);
        herdr.ingress.transcript(&a);
        let lines = herdr.log().len();
        for (attach_nonce, change, verdict) in [
            (
                "another-launch",
                (|_: &mut HerdrPaneEvidence| {}) as fn(&mut HerdrPaneEvidence),
                HostReconcile::Pending(Match),
            ),
            (
                nonce.as_str(),
                |e| e.root.as_mut().unwrap().pid += 9,
                HostReconcile::Pending(Mismatch(HerdrMismatch::RootReplaced)),
            ),
        ] {
            let reader = herdr.pane(&nonce, change);
            let attached = herdr.launched(attach_nonce, &a, &reader);
            assert_eq!(attached, HerdrSourceAttach::Refused(verdict));
            assert_eq!(herdr.bound(), None, "{attach_nonce}");
            assert_eq!(herdr.log().len(), lines, "{attach_nonce}");
            assert_eq!(herdr.row().0, Some(HostedState::Pending));
        }
    }
    {
        // A failed append publishes nothing and binds nothing, even with an earlier record of this
        // execution in the log that would pass as its baseline.
        let herdr = &mut Herdr::new("append");
        let (a, old) = (uuid(), uuid());
        let nonce = herdr.launch(&a);
        let old_path = herdr.ingress.transcript(&old);
        crate::services::tui_prompt_dedupe::register_tmux_channel(herdr.logical(), herdr.channel);
        register_tmux_runtime_binding(
            herdr.logical(),
            crate::services::claude_tui::hook_server::observation_ingress::tests::claude(
                &old_path, &old,
            ),
        );
        assert_eq!(
            herdr.log().last().unwrap().execution_nonce.as_deref(),
            Some(nonce.as_str())
        );
        herdr.ingress.transcript(&a);
        let reader = herdr.pane(&nonce, |_| {});
        APPEND_FAULT.with(|fault| fault.set(Some("write")));
        let attached = herdr.launched(&nonce, &a, &reader);
        APPEND_FAULT.with(|fault| fault.set(None));
        assert_eq!(attached, HerdrSourceAttach::NotPublished);
        assert_eq!(herdr.row().0, Some(HostedState::Pending));
        assert_eq!(
            herdr.bound().unwrap().output_path,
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
    impl HerdrExecutionReader for Reading<'_> {
        fn endpoint(&self) -> Option<&HerdrEndpointId> {
            self.pane.endpoint()
        }

        fn read_pane(&self, id: &str) -> HerdrPaneReading {
            self.pane.read_pane(id)
        }

        fn read_pane_with_peer(&self, id: &str) -> (HerdrPaneReading, Option<ServerWitness>) {
            let count = self.reads.fetch_add(1, Ordering::SeqCst);
            if self.refusal == Some(count) {
                return (HerdrPaneReading::Missing, None);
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
        let herdr = &mut Herdr::new(fault);
        let session = uuid();
        let transcript = herdr.ingress.transcript(&session);
        let nonce = herdr.launch(&session);
        let pane = herdr.pane(&nonce, |_| {});
        assert!(matches!(
            herdr.launched(&nonce, &session, &pane),
            HerdrSourceAttach::Published { bound: true, .. }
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
                channel_id: herdr.channel,
                provider: "claude",
                tmux_session: herdr.logical(),
                session_id: Some(&cleared),
                path,
                replaced: None,
                cause: CauseSource::Hook(BindingCause::Clear),
                hook: Some(&hook),
            };
            with_tmux_source_authority(herdr.logical(), |_| {
                binding_events::record_pending(&proposal).unwrap();
            });
            assert!(awaits_own_clear(herdr.channel, herdr.logical(), &nonce));
        }
        let previous = herdr.log();
        let HostedLookup::Found(row) = herdr.rt.block_on(load(&herdr.pool, &herdr.owner)) else {
            panic!("canonical Bound row");
        };
        dedupe::reset_state_for_tests();
        dedupe::release_herdr_execution(herdr.logical(), &nonce);
        let logical = herdr.logical().to_owned();
        let after_first = || match fault {
            "successor" => dedupe::admit_herdr_execution(&logical, "successor"),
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
            dedupe::admit_herdr_execution(&logical, &nonce);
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
        let attached = herdr.rt.block_on(attach_restarted_herdr_source(
            &herdr.pool,
            &row,
            herdr.channel,
            &reader,
        ));
        assert_eq!(
            reader.reads.load(Ordering::SeqCst),
            if refusal == Some(0) { 1 } else { 2 }
        );
        assert_eq!(
            herdr.log(),
            previous,
            "{fault} cannot append a different source"
        );
        if refusal.is_some() {
            assert_eq!(attached, HerdrSourceAttach::Refused(HostReconcile::Missing));
            assert_eq!(dedupe::herdr_listing(&logical), Some((nonce, false)));
        } else if fault == "exact" {
            assert!(matches!(
                attached,
                HerdrSourceAttach::Published { bound: true, .. }
            ));
            assert!(dedupe::admitted_herdr_source_at(
                herdr.channel,
                &logical,
                &nonce
            ));
        } else if fault == "own-clear" {
            assert_eq!(attached, HerdrSourceAttach::AwaitingClear);
            assert!(
                herdr.bound().is_none(),
                "a clear can admit its own nonce without republishing the old source"
            );
            assert_eq!(dedupe::herdr_listing(&logical), Some((nonce, true)));
        } else if matches!(fault, "route" | "clear-route") {
            assert_eq!(attached, HerdrSourceAttach::NotPublished, "{fault}");
            assert!(herdr.bound().is_none(), "{fault}");
            assert!(
                !dedupe::admitted_herdr_source_at(herdr.channel, &logical, &nonce),
                "{fault}"
            );
            assert_eq!(
                dedupe::herdr_listing(&logical),
                Some((nonce, false)),
                "{fault}"
            );
        } else {
            let expected = if fault == "source" {
                HerdrSourceAttach::SourceUnproven
            } else {
                HerdrSourceAttach::NotPublished
            };
            assert_eq!(attached, expected, "{fault}");
            assert!(herdr.bound().is_none(), "{fault}");
            let listing = match fault {
                "successor" => Some(("successor".into(), true)),
                "source" => Some((nonce, false)),
                _ => None,
            };
            assert_eq!(dedupe::herdr_listing(&logical), listing);
        }
    }
}

// A Herdr launch on a channel O owns: the writer posts its result, and after a stop with the next
// result unread, the restarted host takes its store back and posts each result once.
#[test]
fn a_herdr_launch_then_a_writer_stop_posts_each_result_once_from_the_store_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::writer::actor::POLL_INTERVAL;
    use crate::services::tui_o::writer::host::{HostParts, Readiness, start};
    let herdr = &mut Herdr::new("o-resume");
    let (channel, logical) = (herdr.channel, herdr.logical().to_owned());
    let baseline = uuid();
    let baseline_path = herdr.ingress.path(&baseline);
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
    // The writer's readiness is this host's own, so the launch gate is told it accepts work.
    let _launch_gate = crate::services::herdr_launch::force_writer_accepts(Some(true));
    assert!(
        crate::services::herdr_launch::o_writer_ready(channel, RuntimeHandoffKind::ClaudeTui),
        "O owns the channel on a seeded store: {:?}",
        io.alarms.0.lock().unwrap()
    );

    let a = uuid();
    let transcript = herdr.ingress.transcript(&a);
    let nonce = herdr.launch(&a);
    let reader = herdr.pane(&nonce, |_| {});
    let attached = herdr.launched(&nonce, &a, &reader);
    assert!(
        matches!(attached, HerdrSourceAttach::Published { bound: true, .. }),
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
    // Idle polls around the new result leave it to the writer, which posts it once.
    let shared = crate::services::discord::make_shared_data_for_tests();
    idle_polls_leave_the_herdr_source(herdr, &shared);
    polls(3);
    result("m1", "posted before the stop");
    idle_polls_leave_the_herdr_source(herdr, &shared);
    polls(3);
    idle_polls_leave_the_herdr_source(herdr, &shared);
    polls(3);
    assert_eq!(
        posts.to(channel),
        ["posted before the stop"],
        "{:?}",
        io.alarms.0.lock().unwrap()
    );
    // Recorded with no poll in between, so the stopped writer never read it.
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

fn idle_polls_leave_the_herdr_source(
    herdr: &Herdr,
    shared: &Arc<crate::services::discord::SharedData>,
) {
    use super::super::source_tick::{claude_source_phase, codex_source_phase};
    let _hosts =
        crate::config::session_hosts::force_for_test(None, &[(herdr.channel, "test-node")]);
    let bound = herdr.bound();
    let provenance = herdr.log();
    for _ in 0..3 {
        herdr.rt.block_on(async {
            if herdr.owner.provider == ProviderKind::Codex.as_str() {
                let mut next = tokio::time::Instant::now() + std::time::Duration::from_secs(3600);
                codex_source_phase(shared, &mut next).await;
            } else {
                claude_source_phase(shared).await;
            }
        });
        assert_eq!(herdr.bound(), bound);
        assert_eq!(herdr.log(), provenance);
    }
}

#[test]
fn an_observed_prompt_names_its_channel_only_while_a_host_is_configured_pg() {
    use poise::serenity_prelude::ChannelId;

    let herdr = &mut Herdr::new("idle-poll");
    let session = uuid();
    herdr.ingress.transcript(&session);
    let nonce = herdr.launch(&session);
    let attached = herdr.launched(&nonce, &session, &herdr.pane(&nonce, |_| {}));
    assert!(matches!(
        attached,
        HerdrSourceAttach::Published { bound: true, .. }
    ));
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(herdr.pool.clone()));
    idle_polls_leave_the_herdr_source(herdr, &shared);
    let (channel, logical) = (herdr.channel, herdr.logical().to_owned());
    let hosts = crate::config::session_hosts::force_for_test(None, &[(channel, "test-node")]);
    let owner = || super::super::owner_channel_for_tmux_session(&ProviderKind::Claude, &logical);
    assert_eq!(owner(), Some(ChannelId::new(channel)));
    drop(hosts);
    let _unconfigured = crate::config::session_hosts::force_for_test(None, &[]);
    assert_eq!(owner(), None);
}

fn attach_codex(herdr: &mut Herdr, session: &str) -> (String, SourceId, Pane) {
    let nonce = herdr.launch(session);
    bind_codex(herdr, session, nonce)
}

fn bind_codex(herdr: &Herdr, session: &str, nonce: String) -> (String, SourceId, Pane) {
    let rollout = herdr.ingress.path(session);
    std::fs::write(&rollout, b"").unwrap();
    let (channel, logical) = (herdr.channel, herdr.logical().to_owned());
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
    let latest = herdr.log().pop().unwrap();
    assert_eq!(latest.execution_nonce.as_deref(), Some(nonce.as_str()));
    let source = source_of(&latest).unwrap().clone();
    let reader = herdr.pane(&nonce, |_| {});
    let attached = herdr.rt.block_on(attach_launched_codex_herdr_source(
        &herdr.pool,
        &herdr.owner,
        channel,
        &nonce,
        &source,
        &reader,
    ));
    assert!(
        matches!(attached, HerdrSourceAttach::Published { bound: true, .. }),
        "{attached:?}"
    );
    (nonce, source, reader)
}

#[test]
fn codex_restart_resolves_a_late_rollout_on_the_source_tick_pg() {
    use crate::services::discord::recovery_engine::herdr_reader::reconnect_unless_pending;
    use dedupe::binding_context::{self, CapturedContext, HookBindingEnvelope};
    for bound in [false, true] {
        let runtime = || {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
        };
        let mut herdr = Herdr::with_provider("pending-tick", runtime(), &ProviderKind::Codex);
        let root = herdr.ingress.path("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let session = uuid();
        let initial = if bound { uuid() } else { session.clone() };
        let nonce = herdr.launch_with_root(&initial, Some(root.clone()));
        let logical = herdr.logical();
        if bound {
            bind_codex(&herdr, &initial, nonce.clone());
        } else {
            dedupe::register_codex_herdr_placeholder(logical, herdr.channel);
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
        dedupe::observe_codex_herdr_hook(&session, &hook, Some(&envelope)).unwrap();
        let pending = herdr.log().pop().unwrap();
        assert!(matches!(pending.new, BindingTarget::Pending { .. }));
        let HostedLookup::Found(row) = herdr.rt.block_on(load(&herdr.pool, &herdr.owner)) else {
            panic!("missing launch")
        };
        let HostedRecord::Known(record) = &row.record else {
            panic!("missing execution")
        };
        dedupe::release_herdr_execution(logical, &nonce);
        dedupe::reset_state_for_tests();
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        if bound {
            herdr.rt.block_on(attach_restarted_herdr_source(
                &herdr.pool,
                &row,
                herdr.channel,
                &herdr.pane(&nonce, |_| {}),
            ));
        } else {
            reconnect_unless_pending(herdr.rt.handle(), &herdr.pool, record, &shared, &row);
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
            matches!(herdr.log().pop().unwrap().new,
            BindingTarget::Resolved { pending_seq, source }
            if pending_seq == pending.seq && source.session_id == session),
            "bound={bound}"
        );
        assert_eq!(herdr.bound().unwrap().session_id, Some(session));
        dedupe::release_herdr_execution(logical, &nonce);
    }
}

struct Relaunch {
    host: Arc<Launcher>,
    home: PathBuf,
}

impl HerdrTurnPorts for Relaunch {
    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
        Some(self.host.clone())
    }

    fn hook_events(&self) -> tokio::sync::broadcast::Receiver<HookEvent> {
        tokio::sync::broadcast::channel(1).1
    }

    fn attach(&self, _: &AttachRequest<'_>) -> Result<bool, String> {
        Err("no SessionStart arrives".into())
    }

    fn confirm_bound(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: crate::services::claude::herdr_turn::Confirmed<'_>,
    ) -> Result<(), String> {
        Err("no SessionStart arrives".into())
    }

    fn auth_overlay(&self, _: &str) -> Result<ProviderAuthOverlay, String> {
        let mut overlay = ProviderAuthOverlay::default_for(ProviderKind::Claude);
        overlay.home = Some(self.home.clone());
        Ok(overlay)
    }

    fn owner_port(&self) -> OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }

    fn child(
        &self,
        turn: &HerdrTurn<'_>,
        nonce: &str,
    ) -> Result<Option<Arc<dyn ChildExecution>>, String> {
        crate::services::claude::herdr_turn::child::of(turn, nonce)
    }
}

impl Herdr {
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
fn a_split_first_record_without_a_start_hook_survives_exit_before_turn_end_pg() {
    use crate::services::claude::herdr_turn::{observe_cold_prompt_for_tests, start_offset};
    use crate::services::provider::{CancelToken, cancel_token_claude_interrupt::HerdrTurnStart};
    use crate::services::session_host::herdr_socket_rig_tests::HerdrRig;
    use std::io::Write;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let herdr = &mut Herdr::with_runtime("split-first", rt);
    let rig = HerdrRig::start();
    let _registry = rig.registry_as_on_this_thread("test-node", "herdr.default", "agentdesk");
    let endpoint = HerdrLaunchEndpoint {
        execution_node: "test-node".into(),
        config_key: "herdr.default".into(),
        socket_addr: rig.socket().display().to_string(),
        herdr_session: "agentdesk".into(),
    };
    let session = uuid();
    let nonce = herdr.launch_on(
        &session,
        endpoint.clone(),
        Launcher {
            fixture_grants: Default::default(),
            pane_id: PANE,
            evidence: expected("unused", 100),
        },
        None,
    );
    let reader = herdr.pane(&nonce, |_| {});
    assert!(matches!(
        herdr.launched(&nonce, &session, &reader),
        HerdrSourceAttach::Published { bound: false, .. }
    ));
    let HostedLookup::Found(row) = herdr.rt.block_on(load(&herdr.pool, &herdr.owner)) else {
        panic!("missing launch");
    };
    let HostedRecord::Known(record) = &row.record else {
        panic!("missing execution")
    };
    let path = herdr.ingress.path(&session);
    let token = Arc::new(CancelToken::new());
    token
        .prepare_herdr_interrupt(ProviderKind::Claude, &herdr.owner)
        .record_turn_start(HerdrTurnStart::at_end_of(
            &nonce,
            &path,
            Some(chrono::Utc::now()),
        ));
    let turn = HerdrTurn {
        pool: &herdr.pool,
        owner: herdr.owner.clone(),
        channel_id: herdr.channel,
        endpoint,
        row: Some(&row.record),
        prompt: "first input",
        working_dir: path.parent().unwrap().to_str().unwrap(),
        session_id: None,
        force_fresh: false,
        system_prompt: None,
        model: None,
        effort: None,
        fast_mode: None,
        hook_endpoint: None,
        cancel: Some(token.clone()),
    };
    let mut file = std::fs::File::create(&path).unwrap();
    write!(file, "{}", json!({"type":"mode","sessionId":session})).unwrap();
    start_offset::test_hooks::on_poll_once(
        &path,
        Box::new(move || {
            writeln!(file).unwrap();
            token.mark_completion_cleanup();
        }),
    );
    let (sender, _receiver) = std::sync::mpsc::channel();
    let entered = herdr.rt.enter();
    observe_cold_prompt_for_tests(&turn, record, (&session, path.clone()), sender).unwrap();
    drop(entered);
    herdr.exit_first_turn(&nonce);
    assert_eq!(herdr.saved_session().as_deref(), Some(session.as_str()));
}

#[test]
fn a_message_after_a_first_turn_exit_resumes_only_a_written_transcript_pg() {
    let unfinished = r#"{"type":"user","message":{"role":"user","content":"first message"}}"#;
    let started = format!("{}\n{unfinished}", json!({"type": "mode"}));
    let mut answered = Vec::new();
    for (case, at_attach, at_exit) in [
        ("written", None, None),
        ("missing", None, None),
        ("empty", None, Some("")),
        ("unfinished first line", None, Some(unfinished)),
        ("empty at attach", Some(""), None),
        ("unfinished first line at attach", Some(unfinished), None),
        ("unfinished prompt", Some(started.as_str()), None),
    ] {
        let written = case == "written";
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let herdr = &mut Herdr::with_runtime("first-turn-exit", rt);
        let session = uuid();
        let nonce = herdr.launch(&session);
        let cwd = herdr.ingress.path("cwd").with_extension("");
        let home = herdr.ingress.path("home").with_extension("");
        let bin = home.join("claude");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(&bin, "#!/bin/bash\necho '2.1.0 (Claude Code)'\n").unwrap();
        std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let _bin = herdr
            ._root
            .set_value("AGENTDESK_CLAUDE_PATH", bin.to_str().unwrap());
        let transcript = claude_transcript_path(&cwd, &session, Some(&home)).unwrap();
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        if written {
            let body = format!("{}\n", json!({"type": "mode", "sessionId": session}));
            std::fs::write(&transcript, &body).unwrap();
            let (dev, ino) = file_identity(&std::fs::metadata(&transcript).unwrap());
            let cursor = Cursor {
                source: SourceId {
                    session_id: session.clone(),
                    path: transcript.clone(),
                    dev,
                    ino,
                },
                captured_through: body.len() as u64,
                prefix_hash: hex::encode(Sha256::digest(body.as_bytes())),
                retired: false,
                transition_cleanup: None,
            };
            let cursors = crate::config::runtime_root()
                .unwrap()
                .join("o_store")
                .join(CHANNEL)
                .join("cursor");
            std::fs::create_dir_all(&cursors).unwrap();
            std::fs::write(
                cursors.join("source.json"),
                serde_json::to_vec(&cursor).unwrap(),
            )
            .unwrap();
        }
        if let Some(body) = at_attach {
            let mode = json!({"type": "mode", "sessionId": session}).to_string();
            let body = body.replace(&json!({"type": "mode"}).to_string(), &mode);
            std::fs::write(&transcript, body).unwrap();
        }
        let reader = herdr.pane(&nonce, |_| {});
        let attached = herdr.rt.block_on(attach_launched_herdr_source(
            &herdr.pool,
            &herdr.owner,
            herdr.channel,
            &nonce,
            &session,
            &transcript,
            &reader,
        ));
        let HerdrSourceAttach::Published { bound, .. } = attached else {
            panic!("{case}: {attached:?}");
        };
        if let Some(body) = at_exit {
            std::fs::write(&transcript, body).unwrap();
        }
        let retired = herdr.exit_first_turn(&nonce);
        let saved = herdr.saved_session();

        let ports = Relaunch {
            host: Arc::new(Launcher {
                fixture_grants: Default::default(),
                pane_id: "pane-8",
                evidence: expected("unused", 100),
            }),
            home,
        };
        let turn = HerdrTurn {
            pool: &herdr.pool,
            owner: herdr.owner.clone(),
            channel_id: herdr.channel,
            endpoint: HerdrLaunchEndpoint {
                execution_node: "test-node".into(),
                config_key: "herdr.default".into(),
                socket_addr: "/adk/herdr.sock".into(),
                herdr_session: "agentdesk".into(),
            },
            row: Some(&retired),
            prompt: "next message",
            working_dir: cwd.to_str().unwrap(),
            session_id: saved.as_deref(),
            force_fresh: false,
            system_prompt: None,
            model: None,
            effort: None,
            fast_mode: None,
            hook_endpoint: Some("http://127.0.0.1:9".into()),
            cancel: None,
        };
        let entered = herdr.rt.enter();
        let error = crate::services::claude_tui::owner_input::with_scope(
            "claude".into(),
            json!({"_attempt": {"identity": {"primary": 71, "queued_generation": 8}}}),
            herdr.channel,
            Arc::new(|_| Ok(())),
            Arc::new(|_, _| Ok(())),
            Arc::new(|_| Ok(())),
            || launched_source_for_test(&turn, herdr.rt.handle(), &ports),
        )
        .err()
        .expect("no SessionStart arrives");
        drop(entered);
        let (_, raw) = herdr.row();
        let next = raw.unwrap()["execution_nonce"].as_str().unwrap().to_owned();
        let context =
            crate::services::tui_prompt_dedupe::binding_context::execution_context("claude", &next)
                .unwrap();
        let relaunched = (next != nonce).then(|| {
            (
                context.launch_mode == "resume",
                context.expected_native_session_id.as_deref() == Some(session.as_str()),
            )
        });
        let notices = crate::services::claude::fresh_notice::posted_for_tests(&session);
        answered.push((case, bound, relaunched.ok_or(error), notices));
    }
    let fresh = Ok((false, false));
    assert_eq!(
        answered,
        [
            ("written", true, Ok((true, true)), 0),
            ("missing", false, fresh.clone(), 0),
            ("empty", false, fresh.clone(), 0),
            ("unfinished first line", false, fresh.clone(), 0),
            ("empty at attach", false, fresh.clone(), 0),
            ("unfinished first line at attach", false, fresh.clone(), 0),
            ("unfinished prompt", true, fresh, 0),
        ]
    );
}

#[test]
fn a_codex_first_turn_exit_keeps_its_session_for_the_next_message_pg() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let herdr = &mut Herdr::with_provider("first-turn-exit-codex", rt, &ProviderKind::Codex);
    let session = uuid();
    let (nonce, ..) = attach_codex(herdr, &session);
    herdr.exit_first_turn(&nonce);
    assert_eq!(herdr.saved_session(), Some(session));
}

impl Herdr {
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
    let herdr = &mut Herdr::new("clear-across-bind");
    let session = uuid();
    let nonce = herdr.launch(&session);
    let mut snapshot = herdr.clear_snapshot(&nonce);
    herdr.ingress.transcript(&session);
    let reader = herdr.pane(&nonce, |_| {});
    assert!(matches!(
        herdr.launched(&nonce, &session, &reader),
        HerdrSourceAttach::Published { bound: true, .. }
    ));
    let bound = crate::services::tui_o::writer::physical_end::bound(
        &ProviderKind::Claude,
        herdr.channel,
        herdr.logical(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(bound.nonce(), nonce);
    snapshot.bind(bound.session_id());
    let other = uuid();
    herdr.select(&other);
    let clear = || {
        herdr.rt.block_on(clear_selector_pg(
            &herdr.pool,
            &snapshot,
            uuid::Uuid::new_v4(),
        ))
    };
    assert_eq!(clear(), Ok(SelectorClear::Changed));
    assert_eq!(herdr.saved_session(), Some(other));
    herdr.select(&session);
    assert_eq!(clear(), Ok(SelectorClear::Cleared));
    assert_eq!(herdr.saved_session(), None);
}

#[test]
fn a_launch_bound_after_its_clear_never_brings_the_session_back_pg() {
    use crate::db::dispatched_sessions::rotation_selector::{SelectorClear, clear_selector_pg};
    let herdr = &mut Herdr::new("clear-before-bind");
    let session = uuid();
    let nonce = herdr.launch(&session);
    let snapshot = herdr.clear_snapshot(&nonce);
    let cleared = herdr.rt.block_on(clear_selector_pg(
        &herdr.pool,
        &snapshot,
        uuid::Uuid::new_v4(),
    ));
    assert_eq!(cleared, Ok(SelectorClear::Cleared));
    herdr.ingress.transcript(&session);
    let reader = herdr.pane(&nonce, |_| {});
    herdr.launched(&nonce, &session, &reader);
    assert_eq!(herdr.saved_session(), None);
}

#[test]
fn a_codex_idle_poll_reads_the_admitted_herdr_source_as_no_drift_pg() {
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::writer::actor::POLL_INTERVAL;
    use crate::services::tui_o::writer::host::{HostParts, Readiness, start};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let herdr = &mut Herdr::with_provider("idle-poll-codex", rt, &ProviderKind::Codex);
    let (channel, logical) = (herdr.channel, herdr.logical().to_owned());
    let (nonce, source, reader) = attach_codex(herdr, &uuid());
    let latest = herdr.log().last().unwrap().clone();

    let expected = herdr
        .bound()
        .expect("the launch published its Codex source");
    let HostedLookup::Found(row) = herdr.rt.block_on(load(&herdr.pool, &herdr.owner)) else {
        panic!("canonical Codex row");
    };
    dedupe::release_herdr_execution(&logical, &nonce);
    dedupe::reset_state_for_tests();
    assert_eq!(herdr.bound(), None);
    let restored = herdr.rt.block_on(attach_restarted_herdr_source(
        &herdr.pool,
        &row,
        channel,
        &reader,
    ));
    assert!(matches!(
        restored,
        HerdrSourceAttach::Published { bound: true, .. }
    ));
    let actual = herdr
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
    assert_eq!(herdr.log().last(), Some(&latest));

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
    let shared = crate::services::discord::make_shared_data_for_tests();
    idle_polls_leave_the_herdr_source(herdr, &shared);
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
        idle_polls_leave_the_herdr_source(herdr, &shared);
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
    // The answer once, then the turn's completed footer.
    assert_eq!(posted.len(), 2, "{posted:?}");
    assert_eq!(posted[0], "codex answer");
    crate::services::turn_summary_line::assert_completed_footer(&posted[1]);
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
    polls(2);
}
