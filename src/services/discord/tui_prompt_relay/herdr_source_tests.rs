//! Herdr source attach: launch and restart through the real launch, reconcile and hook receiver.
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::db::dispatched_sessions::hosted_execution::test_support::{expected, owner};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedLocation, HostedState,
};
use crate::services::claude_tui::hook_server::observation_ingress::tests::{Ingress, events, uuid};
use crate::services::herdr_launch::{
    EvidenceProbe, HerdrCreateOutcome, HerdrCreateRequest, HerdrLaunch, HerdrLaunchCommand,
    HerdrLaunchEndpoint, HerdrLaunchHost, HerdrLaunchOutcome, launch_herdr_session,
    unset_herdr_env_before_exec,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::HerdrPaneEvidence;
use crate::services::session_host::{EvidenceGap, RestoreResume, ServerWitness};
use crate::services::session_host::{HerdrMismatch, HerdrUnknown};
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use crate::services::tui_prompt_dedupe::binding_events::{
    APPEND_FAULT, BindingEvent, forget_channel_for_tests,
};
use crate::services::tui_prompt_dedupe::{
    register_tmux_runtime_binding, reset_state_for_tests, runtime_binding_for_tmux_session,
};
use HerdrExecutionMatch::{Match, Mismatch, Unknown};

const CHANNEL: &str = "1479671301387059300";
const PANE: &str = "pane-7";

/// The launch's Herdr side: E7 off, one created pane, its root and provider processes.
struct Launcher {
    pane_id: &'static str,
    evidence: ExpectedExecution,
}

impl HerdrLaunchHost for Launcher {
    fn mode(&self, _: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
        crate::config::session_hosts::EndpointMode::LegacyDedicated
    }

    fn restore_resume(&self, _endpoint: &HerdrLaunchEndpoint) -> RestoreResume {
        RestoreResume::Off {
            witness: ServerWitness::for_test(1),
        }
    }

    fn create(&self, _request: &HerdrCreateRequest) -> HerdrCreateOutcome {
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
}

/// A Claude channel's canonical row, its scratch binding log and transcripts, and the receiver.
pub(crate) struct Herdr {
    pub(crate) ingress: Ingress,
    pub(crate) rt: tokio::runtime::Runtime,
    db: Option<crate::db::auto_queue::test_support::TestPostgresDb>,
    pub(crate) pool: PgPool,
    pub(crate) owner: HostedOwner,
    pub(crate) channel: u64,
    location: Option<HostedLocation>,
    _root: crate::config::TestRuntimeRootGuard,
}

#[test]
fn claude_herdr_launch_source_survives_two_mirror_passes_pg() {
    let herdr = &mut Herdr::new("mirror-preservation");
    let tmux = crate::services::discord::host_defer_gate::tests::ScriptedTmux::install();
    let session = uuid();
    let nonce = herdr.launch(&session);
    herdr.ingress.transcript(&session);
    assert!(matches!(
        herdr.launched(&nonce, &session, &herdr.pane(&nonce, |_| {})),
        HerdrSourceAttach::Published { bound: true, .. }
    ));
    let logical = herdr.logical();
    let before = herdr.bound().unwrap();
    assert_eq!(before.session_id.as_deref(), Some(session.as_str()));
    let mut transcript = std::fs::OpenOptions::new()
        .append(true)
        .open(&before.output_path)
        .unwrap();
    std::io::Write::write_all(&mut transcript, b"\n").unwrap();
    assert!(transcript.metadata().unwrap().len() > before.last_offset);
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(herdr.pool.clone()));
    Arc::get_mut(&mut shared).unwrap().token_hash = herdr.owner.discord_token_hash.clone();
    tmux.take_calls();
    for _ in 0..2 {
        let shared = shared.clone();
        let events = binding_events::test_root();
        herdr.rt.block_on(async {
            tokio::task::spawn_blocking(move || {
                binding_events::set_test_root(events.as_deref());
                super::super::rehydration::rehydrate_existing_claude_tui_bindings(&shared);
                binding_events::set_test_root(None);
            })
            .await
            .unwrap();
        });
        assert_eq!(herdr.bound(), Some(before.clone()));
        assert_eq!(
            dedupe::owner_channel_for_tmux_session(logical),
            Some(herdr.channel)
        );
    }
    assert!(tmux.take_calls().iter().all(|call| !call.contains(logical)));
}

#[test]
fn claude_mirror_pass_defers_after_first_sample_when_herdr_launches_pg() {
    mirror_pass_with_concurrent_herdr_launch(ProviderKind::Claude);
}

#[test]
fn codex_mirror_pass_defers_after_first_sample_when_herdr_launches_pg() {
    mirror_pass_with_concurrent_herdr_launch(ProviderKind::Codex);
}

fn mirror_pass_with_concurrent_herdr_launch(provider: ProviderKind) {
    use super::super::rehydration;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::host_defer_gate::tests::ScriptedTmux;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut herdr = Herdr::with_provider("mirror-race", rt, &provider);
    let name = herdr.logical().to_owned();
    let tmux = ScriptedTmux::install();
    tmux.list(&[&name]);
    let runtime_kind = match provider {
        ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
        ProviderKind::Codex => RuntimeHandoffKind::CodexTui,
        _ => unreachable!(),
    };
    crate::services::tmux_common::write_tmux_runtime_kind_marker(&name, runtime_kind).unwrap();
    let binding = |id: &str, path: PathBuf, last_offset| TuiRuntimeBinding {
        runtime_kind,
        session_id: Some(id.to_owned()),
        output_path: path.to_str().unwrap().to_owned(),
        input_fifo_path: None,
        relay_output_path: None,
        last_offset,
        relay_last_offset: None,
    };
    let old_session = uuid();
    register_tmux_runtime_binding(
        &name,
        binding(&old_session, herdr.ingress.transcript(&old_session), 0),
    );
    dedupe::register_tmux_channel(&name, herdr.channel);
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(herdr.pool.clone()));
    Arc::get_mut(&mut shared).unwrap().token_hash = herdr.owner.discord_token_hash.clone();
    let channel_id = serenity::all::ChannelId::new(herdr.channel);
    shared
        .tmux_watchers
        .restore_owner_channel_for_tmux_session(&name, channel_id);
    let (sampled, wait_for_sample) = channel();
    let (resume, wait_for_launch) = channel();
    let events = binding_events::test_root();
    let pass = herdr.rt.spawn_blocking({
        let shared = shared.clone();
        let provider = provider.clone();
        move || {
            binding_events::set_test_root(events.as_deref());
            rehydration::AFTER_DEAD_PANE_SAMPLE.with_borrow_mut(|hook| {
                *hook = Some(Box::new(move || {
                    sampled.send(()).unwrap();
                    wait_for_launch
                        .recv_timeout(Duration::from_secs(20))
                        .unwrap();
                }));
            });
            match provider {
                ProviderKind::Claude => {
                    rehydration::rehydrate_existing_claude_tui_bindings(&shared)
                }
                ProviderKind::Codex => rehydration::rehydrate_existing_codex_tui_bindings(&shared),
                _ => unreachable!(),
            }
            binding_events::set_test_root(None);
        }
    });
    wait_for_sample
        .recv_timeout(Duration::from_secs(20))
        .unwrap();
    let first = tmux.take_calls();
    assert_eq!(first.iter().filter(|call| call.contains(&name)).count(), 1);

    let session = uuid();
    let nonce = herdr.launch(&session);
    assert!(matches!(
        crate::services::tmux_common::host_marker::read_host_kind_marker(&name),
        crate::services::tmux_common::host_marker::HostKindMarker::Known(
            crate::services::session_host::HostKind::Herdr
        )
    ));
    let path = herdr.ingress.transcript(&session);
    let before = binding(&session, path, 1);
    assert!(std::fs::metadata(&before.output_path).unwrap().len() > before.last_offset);
    if provider == ProviderKind::Claude {
        assert!(matches!(
            herdr.launched(&nonce, &session, &herdr.pane(&nonce, |_| {})),
            HerdrSourceAttach::Published { bound: true, .. }
        ));
    }
    register_tmux_runtime_binding(&name, before.clone());
    assert_eq!(herdr.bound(), Some(before.clone()));
    tmux.take_calls();
    resume.send(()).unwrap();
    herdr.rt.block_on(pass).unwrap();

    let calls = tmux.take_calls();
    assert!(
        calls.iter().all(|call| !call.contains(&name)),
        "targeted tmux calls after the Herdr marker: {calls:?}"
    );
    assert_eq!(herdr.bound(), Some(before));
    assert_eq!(
        dedupe::owner_channel_for_tmux_session(&name),
        Some(herdr.channel)
    );
    assert_eq!(
        shared.tmux_watchers.owner_channel_for_tmux_session(&name),
        Some(channel_id)
    );
}

#[test]
fn tmux_mirror_pass_defers_when_only_the_generation_changes() {
    use super::super::rehydration;
    use crate::services::discord::host_defer_gate::tests::ScriptedTmux;
    use crate::services::tmux_common::spawn_markers::stamp_session_generation_marker;

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let ingress = Ingress::new();
    let tmux = ScriptedTmux::install();
    let name = "AgentDesk-claude-generation-change";
    let session = uuid();
    let path = ingress.transcript(&session);
    let channel = CHANNEL.parse().unwrap();
    let binding = crate::services::claude_tui::hook_server::observation_ingress::tests::claude(
        &path, &session,
    );
    dedupe::register_tmux_channel(name, channel);
    register_tmux_runtime_binding(name, binding.clone());
    rehydration::AFTER_DEAD_PANE_SAMPLE.with_borrow_mut(|hook| {
        *hook = Some(Box::new(move || {
            assert!(stamp_session_generation_marker(name).is_some());
        }));
    });
    let shared = crate::services::discord::make_shared_data_for_tests();
    rehydration::evict_dead_orphaned_claude_tui_mirrors(&shared);
    let calls = tmux.take_calls();
    assert_eq!(
        calls.iter().filter(|call| call.contains(name)).count(),
        1,
        "targeted tmux probes: {calls:?}"
    );
    assert_eq!(runtime_binding_for_tmux_session(name), Some(binding));
    assert_eq!(dedupe::owner_channel_for_tmux_session(name), Some(channel));
}

#[test]
fn herdr_mirror_evicts_a_prior_tmux_nonce_but_keeps_the_current_herdr_nonce_pg() {
    use super::super::rehydration::evict_dead_orphaned_claude_tui_mirrors;
    use crate::db::dispatched_sessions::hosted_execution::test_support::{record, wire};
    use crate::services::discord::host_defer_gate::tests::ScriptedTmux;
    use crate::services::tmux_common::spawn_markers::stamp_spawn_markers;

    for same_nonce in [false, true] {
        let herdr = Herdr::new(if same_nonce {
            "current-nonce"
        } else {
            "prior-nonce"
        });
        let tmux = ScriptedTmux::install();
        let name = herdr.logical();
        let tmux_nonce = stamp_spawn_markers(name, None).unwrap();
        let session = uuid();
        let path = herdr.ingress.transcript(&session);
        dedupe::register_tmux_channel(name, herdr.channel);
        register_tmux_runtime_binding(
            name,
            crate::services::claude_tui::hook_server::observation_ingress::tests::claude(
                &path, &session,
            ),
        );
        let before = herdr.bound().unwrap();
        let log = herdr.log();
        let event = log.last().unwrap();
        assert_eq!(event.execution_nonce.as_deref(), Some(tmux_nonce.as_str()));
        assert_eq!(source_of(event).unwrap().session_id, session);
        assert!(dedupe::herdr_listing(name).is_none());
        let herdr_nonce = if same_nonce { tmux_nonce } else { uuid() };
        herdr
            .rt
            .block_on(
                sqlx::query("UPDATE sessions SET hosted_execution = $1 WHERE channel_id = $2")
                    .bind(wire(&record(
                        &herdr.owner,
                        &herdr_nonce,
                        HostedState::Bound,
                    )))
                    .bind(CHANNEL)
                    .execute(&herdr.pool),
            )
            .unwrap();

        let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
            herdr.pool.clone(),
        ));
        Arc::get_mut(&mut shared).unwrap().token_hash = herdr.owner.discord_token_hash.clone();
        let events = binding_events::test_root();
        herdr.rt.block_on(async {
            tokio::task::spawn_blocking(move || {
                binding_events::set_test_root(events.as_deref());
                evict_dead_orphaned_claude_tui_mirrors(&shared);
                binding_events::set_test_root(None);
            })
            .await
            .unwrap();
        });

        assert_eq!(
            herdr.bound(),
            same_nonce.then_some(before),
            "same_nonce={same_nonce}"
        );
        assert_eq!(
            dedupe::owner_channel_for_tmux_session(name),
            same_nonce.then_some(herdr.channel)
        );
        assert!(tmux.take_calls().iter().all(|call| !call.contains(name)));
    }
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
            let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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
                pane_id: PANE,
                evidence,
            },
            None,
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
                claude_bin: crate::services::claude_command::ClaudeBinary::from_tmux_wrapper_argv(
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
            endpoint: Some(endpoint),
            owner: self.owner.clone(),
            channel_id: Some(self.channel),
            channel_name: None,
            expected_native_session_id: Some(session.to_owned()),
            resume: false,
            provider_root,
            resume_start: None,
            takeover_ended: crate::services::discord::HERDR_OWNER_PORT.takeover_ended,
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

    fn restarted(&self, reader: &Pane) -> HerdrSourceAttach {
        let (pool, owner, channel) = (&self.pool, &self.owner, self.channel);
        self.rt
            .block_on(attach_restarted_herdr_source(pool, owner, channel, reader))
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

    /// What a dcserver restart forgets: the bindings in memory and the cached log writer.
    fn restart(&self) {
        reset_state_for_tests();
        forget_channel_for_tests(self.channel);
    }

    /// A UserPromptSubmit of the launched session naming `next` as its transcript.
    pub(crate) fn switch_hook(&self, launched: &str, next: &str, id: &str) -> u16 {
        let payload = self.ingress.payload(next, None);
        self.ingress
            .claude_hook("UserPromptSubmit", launched, &payload, Some(id))
    }
}

#[path = "herdr_cold_first_turn_tests.rs"]
mod cold_first_turn;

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

/// Puts a copy at `path` that exists before the old file goes, so the two inodes differ on any
/// filesystem; a delete and recreate may get the same inode back.
fn replace(path: &std::path::Path) {
    let next = path.with_extension("next");
    std::fs::copy(path, &next).unwrap();
    std::fs::rename(&next, path).unwrap();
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

// A restart forgets every in-memory execution fence; the reconnect that restores the source restores
// its fence too, so the notice admission of that source does not wait for a later hook.
#[test]
fn herdr_restart_attach_restores_the_execution_fence_notice_admission_reads_pg() {
    use crate::services::session_host::{HerdrGateRefusal, try_notice_fence};
    let herdr = &mut Herdr::new("fence");
    let a = uuid();
    let nonce = herdr.launch(&a);
    herdr.ingress.transcript(&a);
    let reader = herdr.pane(&nonce, |_| {});
    assert!(matches!(
        herdr.launched(&nonce, &a, &reader),
        HerdrSourceAttach::Published { bound: true, .. }
    ));
    let location = herdr.location.clone().unwrap();
    let configured = crate::config::session_hosts::ChannelEndpoint {
        key: location.endpoint_config_key,
        execution_node: location.execution_node,
        socket_path: location.socket_addr.into(),
        herdr_home: "/unused/test-home".into(),
        herdr_session: location.named_session,
    };
    herdr.restart();
    assert_eq!(
        try_notice_fence(&configured, &nonce, || ()),
        Err(HerdrGateRefusal::NoStoredExecution)
    );
    assert!(matches!(
        herdr.restarted(&reader),
        HerdrSourceAttach::Published { bound: true, .. }
    ));
    assert!(try_notice_fence(&configured, &nonce, || ()).is_ok());
}

// After a restart only a matched Bound execution gets its logged source back, and only while the
// path still names that file; every other verdict leaves the row, the log and memory as they are.
#[test]
fn herdr_restart_attach_restores_only_a_matched_execution_on_its_logged_source_pg() {
    {
        let herdr = &mut Herdr::new("restart");
        let a = uuid();
        let nonce = herdr.launch(&a);
        let transcript = herdr.ingress.transcript(&a);
        let reader = herdr.pane(&nonce, |_| {});
        assert!(matches!(
            herdr.launched(&nonce, &a, &reader),
            HerdrSourceAttach::Published { bound: true, .. }
        ));
        let (lines, row) = (herdr.log().len(), herdr.row());
        type Change = fn(&mut HerdrPaneEvidence);
        let refused: [(&str, Change, HostReconcile); 3] = [
            (
                "root",
                |e| e.root.as_mut().unwrap().pid += 9,
                HostReconcile::Herdr(Mismatch(HerdrMismatch::RootReplaced)),
            ),
            (
                "provider",
                |e| e.provider_process.as_mut().unwrap().start = "9".into(),
                HostReconcile::Herdr(Mismatch(HerdrMismatch::ProviderReplaced)),
            ),
            (
                "nonce",
                |e| e.binding_nonce = Some("other".into()),
                HostReconcile::Herdr(Mismatch(HerdrMismatch::OtherNonce)),
            ),
        ];
        for (label, change, verdict) in refused {
            herdr.restart();
            let reader = herdr.pane(&nonce, change);
            assert_eq!(
                herdr.restarted(&reader),
                HerdrSourceAttach::Refused(verdict),
                "{label}"
            );
            assert_eq!((herdr.bound(), herdr.log().len()), (None, lines), "{label}");
            assert_eq!(herdr.row(), row, "{label}");
        }
        for (label, reader, verdict) in [
            (
                "no endpoint",
                Pane {
                    id: PANE,
                    endpoint: None,
                    reading: HerdrPaneReading::Missing,
                },
                HostReconcile::Herdr(Unknown(HerdrUnknown::ProbeFailed)),
            ),
            (
                "pane gone",
                Pane {
                    id: PANE,
                    endpoint: herdr.location.as_ref().map(HerdrEndpointId::of),
                    reading: HerdrPaneReading::Missing,
                },
                HostReconcile::Missing,
            ),
        ] {
            herdr.restart();
            assert_eq!(
                herdr.restarted(&reader),
                HerdrSourceAttach::Refused(verdict),
                "{label}"
            );
            assert_eq!((herdr.bound(), herdr.log().len()), (None, lines), "{label}");
            assert_eq!(herdr.row(), row, "{label}");
        }

        // A match restores the logged source; Herdr's differing agent session is only reported.
        herdr.restart();
        let reader = herdr.pane(&nonce, |e| e.agent_session_id = Some("agent-b".into()));
        let restored = HerdrSourceAttach::Published {
            bound: true,
            agent_agrees: Some(false),
        };
        assert_eq!(herdr.restarted(&reader), restored);
        let binding = herdr.bound().unwrap();
        assert_eq!(binding.session_id.as_deref(), Some(a.as_str()));
        assert_eq!(binding.output_path, transcript.display().to_string());

        // A continuation the hook adopted is the source a later restart restores, even when Herdr
        // still reports the session the pane left.
        let b = uuid();
        herdr.ingress.transcript(&b);
        assert_eq!(herdr.switch_hook(&a, &b, &uuid()), 202);
        assert_eq!(
            herdr.bound().unwrap().session_id.as_deref(),
            Some(b.as_str())
        );
        herdr.restart();
        let reader = herdr.pane(&nonce, |e| e.agent_session_id = Some(a.clone()));
        assert!(matches!(
            herdr.restarted(&reader),
            HerdrSourceAttach::Published { .. }
        ));
        assert_eq!(
            herdr.bound().unwrap().session_id.as_deref(),
            Some(b.as_str())
        );

        // The logged path now names another file: nothing is published, pinned or not.
        replace(&herdr.ingress.path(&b));
        herdr.restart();
        let reader = herdr.pane(&nonce, |_| {});
        assert_eq!(herdr.restarted(&reader), HerdrSourceAttach::NotPublished);
        assert_eq!(herdr.bound(), None);
    }
    {
        let herdr = &mut Herdr::new("moved");
        let a = uuid();
        let nonce = herdr.launch(&a);
        let path_a = herdr.ingress.transcript(&a);
        let reader = herdr.pane(&nonce, |_| {});
        assert!(matches!(
            herdr.launched(&nonce, &a, &reader),
            HerdrSourceAttach::Published { .. }
        ));
        replace(&path_a);
        herdr.restart();
        assert_eq!(herdr.restarted(&reader), HerdrSourceAttach::NotPublished);
        assert_eq!(
            herdr.bound(),
            None,
            "a stat-only record is not followed to another file"
        );
    }
}

// A refused attach withholds the pane at once: a hook switch is refused until a later attach
// matches, and what the bound source wrote meanwhile is still ahead of its cursor after that.
#[test]
fn a_refused_restart_attach_withholds_hook_switches_until_a_match_pg() {
    {
        let herdr = &mut Herdr::new("hold");
        let a = uuid();
        let nonce = herdr.launch(&a);
        let path_a = herdr.ingress.transcript(&a);
        let reader = herdr.pane(&nonce, |_| {});
        assert!(matches!(
            herdr.launched(&nonce, &a, &reader),
            HerdrSourceAttach::Published { .. }
        ));
        let gone = Pane {
            id: PANE,
            endpoint: herdr.location.as_ref().map(HerdrEndpointId::of),
            reading: HerdrPaneReading::Missing,
        };
        assert_eq!(
            herdr.restarted(&gone),
            HerdrSourceAttach::Refused(HostReconcile::Missing)
        );

        let (b, id) = (uuid(), uuid());
        herdr.ingress.transcript(&b);
        let lines = herdr.log().len();
        assert_eq!(herdr.switch_hook(&a, &b, &id), 425);
        assert_eq!(
            herdr.bound().unwrap().session_id.as_deref(),
            Some(a.as_str())
        );
        assert_eq!(herdr.log().len(), lines, "a withheld switch logs nothing");

        // A prompt written after the refusal is still what the idle relay scans once admitted.
        let cursor = herdr.bound().unwrap().last_offset;
        let prompt = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "text", "text": "unread prompt"}]}, "sessionId": a});
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path_a)
            .and_then(|mut file| {
                std::io::Write::write_all(&mut file, format!("{prompt}\n").as_bytes())
            })
            .unwrap();
        assert!(matches!(
            herdr.restarted(&reader),
            HerdrSourceAttach::Published { .. }
        ));
        assert_eq!(herdr.bound().unwrap().last_offset, cursor);
        let scan = super::super::scan_claude_idle_transcript_for_prompt(&path_a, cursor);
        assert!(
            matches!(&scan, Ok(super::super::ClaudeIdleTranscriptScan::Prompt { prompt, .. })
                if prompt == "unread prompt"),
            "{scan:?}"
        );

        // A matched attach admits the pane again and the same request is taken.
        assert_eq!(herdr.switch_hook(&a, &b, &id), 202);
        assert_eq!(
            herdr.bound().unwrap().session_id.as_deref(),
            Some(b.as_str())
        );
    }
    {
        // A new execution of the same source is held from its launch, so its refusal leaves no
        // admission of the earlier execution open.
        let herdr = &mut Herdr::new("superseded");
        let a = uuid();
        herdr.ingress.transcript(&a);
        let older = herdr.launch(&a);
        let reader = herdr.pane(&older, |_| {});
        assert!(matches!(
            herdr.launched(&older, &a, &reader),
            HerdrSourceAttach::Published { bound: true, .. }
        ));
        herdr.retire();
        let nonce = herdr.launch(&a);
        let replaced = herdr.pane(&nonce, |e| e.root.as_mut().unwrap().pid += 9);
        let refused = herdr.launched(&nonce, &a, &replaced);
        assert!(
            matches!(refused, HerdrSourceAttach::Refused(_)),
            "{refused:?}"
        );
        let (b, lines) = (uuid(), herdr.log().len());
        herdr.ingress.transcript(&b);
        assert_eq!(herdr.switch_hook(&a, &b, &uuid()), 425);
        let bound = herdr.bound().unwrap().session_id;
        assert_eq!((bound, herdr.log().len()), (Some(a.clone()), lines));
    }
}

/// Logs a SessionStart(`source`) Pending of `session` on the pane under `nonce`'s spawn marker.
fn log_pending(herdr: &Herdr, nonce: &str, session: &str, source: &str) {
    log_under(herdr, nonce, session, source, |proposal| {
        binding_events::record_pending(proposal).unwrap();
    });
}

/// Logs `session`'s file as a verified Source under `nonce`'s spawn marker.
fn log_source(herdr: &Herdr, nonce: &str, session: &str) {
    let path = herdr.ingress.transcript(session);
    let source = SourceId {
        session_id: session.into(),
        path,
        dev: 1,
        ino: 1,
    };
    log_under(herdr, nonce, session, "startup", |proposal| {
        binding_events::record_verified(proposal, &source).unwrap();
    });
}

/// Records under `nonce`'s spawn marker, then puts back the marker the launch left.
fn log_under(
    herdr: &Herdr,
    nonce: &str,
    session: &str,
    source: &str,
    record: impl FnOnce(&binding_events::Proposal),
) {
    let marker = crate::services::tmux_common::session_temp_path(herdr.logical(), "spawn_nonce");
    let launched = std::fs::read_to_string(&marker).unwrap();
    std::fs::write(&marker, nonce).unwrap();
    let hook = binding_events::HookSignal::from_payload_for_test(
        "session_start",
        &json!({"source": source}),
    );
    let path = herdr.ingress.path(session).display().to_string();
    let proposal = binding_events::Proposal {
        channel_id: herdr.channel,
        provider: "claude",
        tmux_session: herdr.logical(),
        session_id: Some(session),
        path: &path,
        replaced: None,
        cause: binding_events::CauseSource::Hook(hook.cause_for_test()),
        hook: Some(&hook),
    };
    with_tmux_source_authority(herdr.logical(), |_| record(&proposal));
    std::fs::write(&marker, launched).unwrap();
}

fn admitted(herdr: &Herdr) -> bool {
    crate::services::tui_prompt_dedupe::herdr_claim_admission(herdr.logical(), true).is_ok()
}

/// The first prompt hook of `session`, naming its own new transcript.
fn first_prompt(herdr: &Herdr, session: &str) -> u16 {
    herdr.ingress.transcript(session);
    let payload = herdr.ingress.payload(session, None);
    herdr
        .ingress
        .claude_hook("UserPromptSubmit", session, &payload, Some(&uuid()))
}

// T-R4: a restart on the execution's own clear Pending, taken from its own source, admits input
// and restores no source or cursor; another execution's, or one from another source, admits none.
#[test]
fn t_r4_a_restart_on_its_own_clear_pending_admits_input_without_a_source_pg() {
    for case in ["own", "other nonce", "from another source"] {
        let herdr = &mut Herdr::new(&format!("clear-{}", case.replace(' ', "-")));
        let a = uuid();
        let nonce = herdr.launch(&a);
        herdr.ingress.transcript(&a);
        let reader = herdr.pane(&nonce, |_| {});
        assert!(matches!(
            herdr.launched(&nonce, &a, &reader),
            HerdrSourceAttach::Published { bound: true, .. }
        ));
        let other = "fedcba9876543210fedcba9876543210";
        let y = uuid();
        match case {
            "own" => log_pending(herdr, &nonce, &y, "clear"),
            "other nonce" => log_pending(herdr, other, &y, "clear"),
            _ => {
                log_source(herdr, other, &uuid());
                log_pending(herdr, &nonce, &y, "clear");
            }
        }
        let (lines, row) = (herdr.log().len(), herdr.row());
        herdr.restart();
        let attached = herdr.restarted(&reader);
        assert_eq!((herdr.bound(), herdr.log().len()), (None, lines), "{case}");
        assert_eq!(herdr.row(), row, "{case}");

        // A watcher claim on the pane, which carries its input and relay, is admitted or withheld.
        let admitted = admitted(herdr);
        if case == "own" {
            assert_eq!(
                (attached, admitted),
                (HerdrSourceAttach::AwaitingClear, true)
            );
        } else {
            let refused = (HerdrSourceAttach::NoBaseline, false);
            assert_eq!((attached, admitted), refused, "{case}");
        }
    }
}

// The restart pass leaves an execution this process launched: a re-attach would refuse its
// waiting compact and withhold the pane, but it stays admitted and takes its next prompt.
#[test]
fn the_restart_pass_leaves_an_execution_this_process_launched_pg() {
    use crate::services::discord::recovery_engine::herdr_reader::{
        ReconnectCounts, reconnect_counts, reconnect_restarted_herdr_with_shared,
    };
    let herdr = &mut Herdr::new("launched-here");
    let a = uuid();
    let nonce = herdr.launch(&a);
    herdr.ingress.transcript(&a);
    let reader = herdr.pane(&nonce, |_| {});
    assert!(matches!(
        herdr.launched(&nonce, &a, &reader),
        HerdrSourceAttach::Published { bound: true, .. }
    ));
    let y = uuid();
    log_pending(herdr, &nonce, &y, "compact");
    let (pool, logical, log_root) = (
        herdr.pool.clone(),
        herdr.logical().to_owned(),
        binding_events::test_root(),
    );
    let pass = async move {
        tokio::task::spawn_blocking(move || {
            binding_events::set_test_root(log_root.as_deref());
            let rig = crate::services::session_host::herdr_socket_rig_tests::HerdrRig::start();
            let _registry = rig.registry_on_this_thread();
            let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
            // The listing a launch in this process leaves on the pane.
            admit_herdr_execution(&logical, &nonce);
            reconnect_restarted_herdr_with_shared(
                &crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool)),
                &crate::services::provider::ProviderKind::Claude,
            );
            reconnect_counts()
        })
        .await
    };
    let counts = herdr.rt.block_on(pass).unwrap();
    assert_eq!(counts, ReconnectCounts::default());
    assert!(admitted(herdr));
    assert_eq!(first_prompt(herdr, &y), 202);
}

// O begins a channel's era only on a binding baseline its log names: a Herdr launch's own source
// is one, and a refused launch leaves none.
#[test]
fn the_o_switch_takes_a_herdr_channel_only_on_the_source_its_launch_logged_pg() {
    use crate::services::tui_o::store::{InitSource, Initialized, OStore, StoreConfig};
    use crate::services::tui_o::writer::binding::BindingLog;
    use crate::services::tui_o::writer::switch::{Excluded, begin_era_checked};
    for admitted in [true, false] {
        let herdr = &mut Herdr::new(if admitted { "o-taken" } else { "o-left" });
        let a = uuid();
        let nonce = herdr.launch(&a);
        let transcript = herdr.ingress.transcript(&a);
        let change: fn(&mut HerdrPaneEvidence) = match admitted {
            true => |_| {},
            false => |e| e.root.as_mut().unwrap().pid += 9,
        };
        let reader = herdr.pane(&nonce, change);
        herdr.launched(&nonce, &a, &reader);
        let (dev, ino) = file_identity(&std::fs::metadata(&transcript).unwrap());
        let source_id = SourceId {
            session_id: a.clone(),
            path: transcript,
            dev,
            ino,
        };
        let init = Initialized {
            policy_parent: None,
            channel: herdr.channel,
            sources: vec![InitSource {
                source_id,
                delivery_start: 0,
                prefix_hash: String::new(),
            }],
            initial_anchor: 1,
            build_digest: "b".into(),
            at: chrono::Utc::now(),
        };
        let o_root = tempfile::tempdir().unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, o_root.path())
            .unwrap()
            .unwrap();
        let channels = [herdr.channel];
        let (era, excluded) = begin_era_checked(
            &store,
            &crate::services::session_host::surface_policy::InitScope::fixture(&channels),
            &channels,
            chrono::Utc::now(),
            &BindingLog,
            |_| Ok(init.clone()),
        )
        .unwrap();
        let reason = "no binding event binds a source attached at the switch";
        let left = Excluded {
            channel: herdr.channel,
            reason: reason.into(),
        };
        match admitted {
            true => assert_eq!(
                (era.initial_channels, excluded),
                (channels.to_vec(), vec![])
            ),
            false => assert_eq!((era.initial_channels, excluded), (vec![], vec![left])),
        }
    }
}

/// The gateway side of an O writer host reading the binding log the launch wrote; the posts
/// survive a restart so each result's posts can be counted.
struct LaunchedLog {
    posts: Arc<crate::services::tui_o::writer::host::test_io::Posts>,
    alarms: crate::services::tui_o::writer::host::test_io::Alarms,
}

impl crate::services::tui_o::writer::host::HostIo for LaunchedLog {
    type Port = crate::services::tui_o::writer::host::test_io::Posts;
    type Lease = crate::services::tui_o::writer::host::test_io::AnyLease;
    type Alarms = crate::services::tui_o::writer::host::test_io::Alarms;
    type Bindings = crate::services::tui_o::writer::binding::ChannelBindingLog;

    fn port(&self) -> impl Future<Output = Arc<Self::Port>> + Send {
        std::future::ready(Arc::clone(&self.posts))
    }

    fn lease(&self) -> Self::Lease {
        crate::services::tui_o::writer::host::test_io::AnyLease
    }

    fn alarms(&self) -> Self::Alarms {
        self.alarms.clone()
    }

    fn bindings(
        &self,
        channel: u64,
        provider: crate::services::tui_o::shadow::ShadowProvider,
    ) -> Arc<Self::Bindings> {
        Arc::new(crate::services::tui_o::writer::binding::ChannelBindingLog::new(channel, provider))
    }

    fn activation_facts(
        &self,
        _: u64,
        _: crate::services::tui_o::shadow::ShadowProvider,
    ) -> impl Future<
        Output = Result<crate::services::tui_o::writer::activation::ActivationFacts, String>,
    > + Send {
        std::future::ready(Ok(Default::default()))
    }

    fn local_custody(
        &self,
        _: u64,
        _: crate::services::tui_o::shadow::ShadowProvider,
    ) -> Result<crate::services::tui_o::writer::host::Custody, String> {
        Ok(crate::services::tui_o::writer::host::Custody::Free)
    }

    fn legacy(&self) -> Arc<dyn crate::services::tui_o::writer::adoption::LegacyView> {
        Arc::new(crate::services::tui_o::writer::adoption::NoLegacy)
    }

    fn legacy_busy(&self, _: u64) -> impl Future<Output = bool> + Send {
        std::future::ready(false)
    }

    fn relaying(&self, _: u64) -> bool {
        false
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
    // Legacy's pane started an empty session before O took the channel.
    let legacy = uuid();
    let legacy_path = herdr.ingress.path(&legacy);
    std::fs::write(&legacy_path, b"").unwrap();
    dedupe::register_tmux_channel(&logical, channel);
    dedupe::register_launched_tmux_runtime_binding(
        &logical,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: legacy_path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(legacy.clone()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );

    let runtime_root = crate::config::runtime_root().unwrap();
    let _selected =
        crate::services::tui_o::cutover::test_override::force_candidates(&[(channel, ClaudeTui)]);
    let gate = Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
    gate.acquired();
    let posts = Arc::new(crate::services::tui_o::writer::host::test_io::Posts::default());
    let writer = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    let polls = |count: u32| {
        writer.block_on(async { tokio::time::sleep(POLL_INTERVAL * count).await });
    };
    let host = || {
        let io = Arc::new(LaunchedLog {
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
    let halted = |io: &LaunchedLog| {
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
    polls(3);
    result("m1", "posted before the stop");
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
