use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};

use axum::http::HeaderMap;
use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use tokio::task::block_in_place;

use super::*;
use crate::config::session_hosts::{ForcedSessionHosts, force_config_for_test};
use crate::config::{TestEnvVarGuard, TestRuntimeRootGuard};
use crate::db::dispatched_sessions::hosted_execution::bind_published_source_pg;
use crate::db::dispatched_sessions::hosted_execution::test_support::{TOKEN, owner};
use crate::db::session_transcripts::{
    RecentContextBoundary, RecentContextBoundaryKind, record_recent_context_boundary,
};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::host_observation::EffortResume;
use crate::domain::provider_auth_profile::ProviderAuthOverlay;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude::hosted_turn::{AttachRequest, ChildExecution, Confirmed, child};
use crate::services::claude_tui::hook_server::{
    self, HookEndpointGuard, HookEvent, HookEventKind, observation_ingress,
};
use crate::services::claude_tui::owner_input::{CreatedSubmit, install_launch};
use crate::services::claude_tui::readiness;
use crate::services::claude_tui::transcript_tail::claude_transcript_path;
use crate::services::codex::hosted_turn::restart_intent;
use crate::services::hosted_admission::{Admission, ForcedAdmission, force_for_test};
use crate::services::hosted_launch::{
    OwnerPort, force_writer_accepts, o_store_for_test, o_writer_ready,
};
use crate::services::runtime_store::channel_prefs::terminals;
use crate::services::session_host::hosted::pane_probe::{HostOs, ProcessOs};
use crate::services::session_host::registry::session_core_rig_tests::{
    CoreSession, FakeCore, World, boot_with_runtime,
};
use crate::services::session_host::surface_policy::{
    ForcedRelation, Relation, force_relation_for_test,
};
use crate::services::session_host::thread_host::{
    begin_switch, end_switch, note_live, registration, switching,
};
use crate::services::session_host::{
    HostStatusObservation, session_temp_path, with_tmux_source_authority,
};
use crate::services::session_transition::{
    SessionTransitionHost, SessionTransitionLocks, UnplacedLease,
};
use crate::services::tui_o::cutover::test_override::{force_channels, shared_channels};
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::store::spool::{Cursor, source_key};
use crate::services::tui_prompt_dedupe::binding_context::{
    BINDING_HEADER, BindingContext, CapturedContext, HookBindingEnvelope,
};
use crate::services::tui_prompt_dedupe::binding_events::{
    self as events, BindingTarget, HookSignal, SourceId,
};
use crate::services::tui_prompt_dedupe::{self as dedupe};
use crate::services::turn_host::{
    ExecutionMode, HostedTurnPlan, TurnHost, for_observation_in_mode,
};
use crate::test_support::wait::WAIT_CAP;

pub const NODE: &str = "test-node";
const PROMPT: &str = "첫 질문 @/tmp/a.txt";
const CORES: [HostKind; 2] = [HostKind::HerdrCore, HostKind::Rex];

#[derive(Clone, Copy, Debug)]
enum TranscriptStart {
    Missing,
    Empty,
    Init,
}

fn admit_under(root: &Path) -> ForcedAdmission {
    force_for_test(Admission::new(true, Some(root.join("admission-off"))))
}

pub struct Rig {
    pub channel: u64,
    parent: Option<(u64, ForcedRelation)>,
    pub provider: ProviderKind,
    pub pool: PgPool,
    owner: HostedOwner,
    cores: [FakeCore; 2],
    home: PathBuf,
    opened: TranscriptStart,
    pub prompt: &'static str,
    pub model: Option<&'static str>,
    effort: Option<&'static str>,
    pub fast: Option<bool>,
    resumes: Mutex<Option<EffortResume>>,
    locks: SessionTransitionLocks,
    hooks: broadcast::Sender<HookEvent>,
    _endpoint: HookEndpointGuard,
    _hosting: crate::services::provider_hosting::ForcedHosting,
    _forced: (ForcedSessionHosts, ForcedAdmission, Vec<TestEnvVarGuard>),
    boot: Arc<crate::config::Config>,
    _db: TestPostgresDb,
    root: TestRuntimeRootGuard,
}

impl Rig {
    pub async fn start(host: HostKind, provider: ProviderKind, channel: u64) -> Self {
        Self::open(host, provider, channel, None).await
    }

    pub async fn open(
        host: HostKind,
        provider: ProviderKind,
        channel: u64,
        parent: Option<u64>,
    ) -> Self {
        let rig = Self::vacant(host, provider, channel, parent, Some("tui")).await;
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                   discord_token_hash, channel_id)
             VALUES ($1, $2, 'idle', 'discord_channel', $3, $4)",
        )
        .bind(rig.session_key())
        .bind(rig.provider.as_str())
        .bind(TOKEN)
        .bind(channel.to_string())
        .execute(&rig.pool)
        .await
        .unwrap();
        rig
    }

    async fn vacant(
        host: HostKind,
        provider: ProviderKind,
        channel: u64,
        parent: Option<u64>,
        runtime: Option<&str>,
    ) -> Self {
        let configured = parent.unwrap_or(channel).to_string();
        let root = TestRuntimeRootGuard::with_env_lock();
        events::set_test_root(Some(root.path()));
        readiness::initialize();
        let home = root.path().join("home");
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        let cli = |name: &str, script: &str| {
            let path = root.path().join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(0o700)).unwrap();
            path
        };
        let claude = cli("claude", "#!/bin/sh\necho '2.1.0 (Claude Code)'\n");
        let codex = "#!/bin/sh\n[ \"$1\" = --version ] && echo 'codex-cli 0.160.0' ||\n\
            echo '--dangerously-bypass-hook-trust --no-daemon'\n";
        let codex = cli("codex", codex);
        let set = TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let environment = vec![
            set("AGENTDESK_CLAUDE_PATH", &claude),
            set("AGENTDESK_CODEX_PATH", &codex),
            set("CODEX_HOME", &home),
            set("AGENTDESK_CODEX_DIRECT_TUI_HOOKS", "1".as_ref()),
        ];
        let cores = CORES.map(|kind| FakeCore::start_in(kind, root.path()));
        for core in &cores {
            core.world().pid = Some(std::process::id());
        }
        let [hc, rex] = &cores;
        let boot = boot_with_runtime((NODE, &configured, &provider), host, &[hc, rex], runtime);
        let hosting = crate::services::provider_hosting::ForcedHosting::install(&boot);
        let forced = (
            force_config_for_test(&boot),
            admit_under(root.path()),
            environment,
        );
        let db = TestPostgresDb::create().await;
        let owner = HostedOwner {
            provider: provider.as_str().into(),
            logical_key: format!("AgentDesk-{}-{channel}", provider.as_str()),
            runtime_root: root.path().display().to_string(),
            ..owner(&channel.to_string())
        };
        let relation = |parent| {
            (
                parent,
                force_relation_for_test(channel, Relation::Child { parent }),
            )
        };
        Self {
            channel,
            parent: parent.map(relation),
            provider,
            pool: db.connect_and_migrate().await,
            owner,
            cores,
            home,
            opened: TranscriptStart::Missing,
            prompt: PROMPT,
            model: None,
            effort: None,
            fast: None,
            resumes: Mutex::default(),
            locks: SessionTransitionLocks::default(),
            hooks: broadcast::channel(16).0,
            _endpoint: hook_server::publish_hook_endpoint("http://127.0.0.1:9".into()),
            _forced: forced,
            boot: Arc::new(boot),
            _hosting: hosting,
            _db: db,
            root,
        }
    }

    pub fn thread_installer(&self) -> impl Fn() + Send + Sync + 'static + use<> {
        let (boot, root) = (self.boot.clone(), self.root.path().to_owned());
        let (channel, parent) = (self.channel, self.parent.as_ref().map(|(id, _)| *id));
        let channels = shared_channels();
        move || {
            std::mem::forget((force_config_for_test(&boot), admit_under(&root), channels()));
            std::mem::forget(
                parent.map(|parent| force_relation_for_test(channel, Relation::Child { parent })),
            );
            events::set_test_root(Some(&root));
        }
    }

    pub fn session_key(&self) -> String {
        let (provider, logical) = (self.provider.as_str(), &self.owner.logical_key);
        format!("{provider}/{TOKEN}/{NODE}:{logical}")
    }

    fn typed(&self) -> String {
        let end = if self.provider == ProviderKind::Codex {
            " "
        } else {
            ""
        };
        format!("{PROMPT}{end}")
    }

    pub fn core(&self, kind: HostKind) -> &FakeCore {
        &self.cores[usize::from(kind == HostKind::Rex)]
    }

    pub fn ready_writer(&self) -> impl Sized + use<> {
        let (store, era) = o_store_for_test(self.root.path(), &[self.channel]);
        let mut own = store.open_channel(&era, self.channel).unwrap().unwrap();
        own.set_binding_checkpoint(1).unwrap();
        let kind = if self.provider == ProviderKind::Codex {
            RuntimeHandoffKind::CodexTui
        } else {
            RuntimeHandoffKind::ClaudeTui
        };
        let channels = force_channels(&[(self.channel, kind)]);
        let accepts = force_writer_accepts(Some(true));
        assert!(o_writer_ready(self.channel, kind));
        (channels, accepts)
    }

    pub fn on_local_node(&mut self) {
        self.owner.owner_node = crate::config::session_hosts::local_node().unwrap();
    }

    pub fn answers(&self) {
        for core in &self.cores {
            self.answers_on(core);
        }
    }

    pub fn answers_on(&self, core: &FakeCore) {
        let (starts, takes) = (Program::of(self), Program::of(self));
        core.world().program(
            move |session| starts.start(session),
            move |session| takes.take(session),
        );
    }

    pub fn swallows(&self) {
        for core in &self.cores {
            let starts = Program::of(self);
            core.world()
                .program(move |session| starts.start(session), |_| {});
        }
    }

    fn lose_temp_files(&self) {
        let known = PathBuf::from(session_temp_path(&self.owner.logical_key, "any"));
        for file in std::fs::read_dir(known.parent().unwrap()).unwrap() {
            let file = file.unwrap();
            if (file.file_name().to_string_lossy()).contains(&self.owner.logical_key) {
                std::fs::remove_file(file.path()).unwrap();
            }
        }
    }

    pub fn row(&self) -> HostedObservation {
        let read = load(&self.pool, &self.owner);
        match block_in_place(|| Handle::current().block_on(read)) {
            HostedLookup::Found(row) => row,
            other => panic!("{other:?}"),
        }
    }

    pub fn record(&self) -> HostedExecution {
        match self.row().record {
            HostedRecord::Known(record) => *record,
            other => panic!("{other:?}"),
        }
    }

    pub fn conversation(&self) -> String {
        let read = events::binding_events_since(self.channel, 0).unwrap();
        let held = read.iter().rev().find_map(|event| match &event.new {
            BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
                Some(source.session_id.clone())
            }
            _ => None,
        });
        held.expect("a logged source")
    }

    pub fn end(&self, kind: HostKind) {
        let running = |it: &&mut CoreSession| it.live;
        let mut world = self.core(kind).world();
        world.sessions.iter_mut().find(running).unwrap().end(None);
        drop(world);
        let row = self.row();
        let retired = registry::retire(&self.pool, &row, Scope::Ended);
        block_in_place(|| Handle::current().block_on(retired)).unwrap();
    }

    pub fn transcript(&self, id: &str) -> PathBuf {
        if self.provider == ProviderKind::Claude {
            return claude_transcript_path(&self.home, id, Some(&self.home)).unwrap();
        }
        let day = self.home.canonicalize().unwrap();
        let day = day.join("sessions/2026/12/24");
        day.join(format!("rollout-2026-12-24T07-00-00-{id}.jsonl"))
    }

    pub async fn talks_officially(&self, id: &str) -> EffortResume {
        use crate::db::dispatched_sessions::hosted_execution::test_support::{pending, wire};
        use crate::services::runtime_store::channel_prefs::change_surface;
        use crate::services::session_host::terminal_choice::Range;

        let path = self.transcript(id);
        let from = path.metadata().map_or(0, |file| file.len());
        if from == 0 && self.provider == ProviderKind::Codex {
            let header = json!({"timestamp": Utc::now(), "type": "session_meta", "payload": {
                "id": id, "timestamp": Utc::now(), "source": "vscode", "cwd": self.home,
                "originator": "agentdesk"}});
            append(&path, &[header]);
        }
        let said = match self.provider {
            ProviderKind::Codex => json!({"type": "event_msg", "payload": {
                "type": "task_complete", "turn_id": "official", "last_agent_message": "답"}}),
            _ => json!({"type": "user", "sessionId": id, "timestamp": Utc::now(),
                "message": {"role": "user", "content": "official"}}),
        };
        append(&path, &[said]);
        let path = path.canonicalize().unwrap();
        let spoken = Range {
            provider: String::new(),
            conversation: id.into(),
            from,
            to: Some(path.metadata().unwrap().len()),
            file: Some(path),
        };
        let surface = change_surface(&self.pool, self.channel, |surface| {
            surface.mode = Some(Mode::Stream);
            surface.ranges.push(spoken);
        });
        surface.await.unwrap();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let mut record = pending(&self.owner, &nonce);
        record.source_ref.initial_source = Some("relay".into());
        record.state = HostedState::Retired;
        assert!(record.is_recorded());
        let stored = sqlx::query(
            "UPDATE sessions SET hosted_execution = $1, claude_session_id = $2,
                    raw_provider_session_id = $2, instance_id = $3 WHERE session_key = $4",
        );
        let stored = stored.bind(wire(&record)).bind(id).bind(NODE);
        let stored = stored.bind(self.session_key()).execute(&self.pool);
        assert_eq!(stored.await.unwrap().rows_affected(), 1);
        note_live(self.channel, None);
        EffortResume {
            original: None,
            operation: "restart-operation".into(),
            native_session: id.into(),
            retired_nonce: nonce,
            required: true,
        }
    }

    pub fn notes_settings(&self, id: &str) {
        let applied = json!({"type": "thread_settings_applied", "thread_settings": {}});
        let applied = json!({"type": "event_msg", "payload": applied});
        append(&self.transcript(id), &[applied]);
    }

    pub fn stop_before_the_prompt(&self, kind: HostKind) -> HostedExecution {
        let cancel = Arc::new(CancelToken::new());
        let (starts, stop) = (Program::of(self), Arc::clone(&cancel));
        self.core(kind).world().on_create = Some(Box::new(move |session| {
            starts.start(session);
            stop.cancelled.store(true, Ordering::Relaxed);
        }));
        let stopped = self.turn_with(cancel, None);
        self.answers();
        let left = self.record();
        let placed = left.location.is_some();
        assert_eq!(
            (left.state, placed),
            (HostedState::Pending, true),
            "{stopped:?}"
        );
        assert_eq!(taken(&self.core(kind).world()).last(), Some(&(true, 0)));
        left
    }

    pub fn turn(&self) -> Result<(), String> {
        self.turn_with(Arc::new(CancelToken::new()), None)
    }

    pub fn greeting(&self) -> Result<(), String> {
        restart_intent::scope(Some("restart-operation".into()), || self.turn())
    }

    pub fn turn_selecting(&self, original: &str) -> Result<(), String> {
        self.turn_with(Arc::new(CancelToken::new()), Some(original))
    }

    fn turn_with(&self, cancel: Arc<CancelToken>, session_id: Option<&str>) -> Result<(), String> {
        self.turn_at(cancel, session_id, self.home.to_str().unwrap())
    }

    pub fn turn_at(
        &self,
        cancel: Arc<CancelToken>,
        session_id: Option<&str>,
        working_dir: &str,
    ) -> Result<(), String> {
        let key = self.session_key();
        let (provider, mode) = (&self.provider, ExecutionMode::Interactive);
        let judge =
            for_observation_in_mode(Some(&self.pool), provider, self.channel, Some(&key), mode);
        let plan = match block_in_place(|| Handle::current().block_on(judge)) {
            TurnHost::Hosted(plan) => plan,
            TurnHost::Refused(refusal) => return Err(refusal.to_string()),
            other => panic!("{other:?}"),
        };
        let HostedTurnPlan {
            host: kind,
            endpoint,
            row: observed,
            ..
        } = *plan;
        let row = observed.as_ref().map(|row| &row.record);
        let runs = matches!(row, Some(HostedRecord::Known(record))
            if record.state != HostedState::Retired);
        let child = self.parent.as_ref().filter(|_| !runs).map(|(parent, _)| {
            let row = Ok(observed.clone());
            let ready: fn(u64, RuntimeHandoffKind) -> bool = if registration(self.channel).is_some()
            {
                o_writer_ready
            } else {
                |_, _| true
            };
            ChildLaunchPlan::issue(&self.owner, &endpoint, *parent, &row, None, |_| None, ready)
                .unwrap()
        });
        let (sender, received) = mpsc::channel();
        let (pool, owner, channel_id) = (&self.pool, self.owner.clone(), self.channel);
        let claude_turn = HostedTurn {
            pool,
            owner: owner.clone(),
            channel_id,
            endpoint: endpoint.clone(),
            row,
            prompt: self.prompt,
            working_dir,
            session_id,
            force_fresh: false,
            system_prompt: None,
            model: self.model,
            effort: self.effort,
            fast_mode: None,
            hook_endpoint: Some("http://127.0.0.1:9".into()),
            cancel: Some(Arc::clone(&cancel)),
        };
        let codex_turn = CodexHostedTurn {
            session_id,
            pool,
            owner,
            channel_id,
            endpoint,
            row,
            prompt: self.prompt,
            working_dir,
            system_prompt: None,
            allowed_tools: &[],
            model: self.model,
            effort: None,
            fast_mode: self.fast,
            compact_token_limit: None,
            cancel: Some(cancel),
            bootstrap: false,
        };
        block_in_place(|| match self.provider {
            ProviderKind::Codex => codex(codex_turn, kind, child, self, sender),
            _ => claude(claude_turn, kind, child, self, sender),
        })?;
        if let Some(id) = session_id.filter(|_| self.provider == ProviderKind::Codex) {
            let replies = received.try_iter().filter_map(|message| match message {
                StreamMessage::CodexTuiTerminalDone {
                    result, session_id, ..
                } => Some((result, session_id)),
                _ => None,
            });
            assert_eq!(
                replies.collect::<Vec<_>>(),
                [("답".to_string(), Some(id.to_string()))]
            );
        }
        Ok(())
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        end_switch(self.channel, false);
        note_live(self.channel, None);
        events::set_test_root(None);
    }
}

struct Program {
    provider: ProviderKind,
    channel: u64,
    root: PathBuf,
    home: PathBuf,
    opened: TranscriptStart,
    hooks: broadcast::Sender<HookEvent>,
}

impl Program {
    fn of(rig: &Rig) -> Self {
        Self {
            provider: rig.provider.clone(),
            channel: rig.channel,
            root: rig.root.path().to_owned(),
            home: rig.home.clone(),
            opened: rig.opened,
            hooks: rig.hooks.clone(),
        }
    }

    fn context(&self, session: &CoreSession) -> BindingContext {
        execution_context(self.provider.as_str(), &session.key).unwrap()
    }

    fn envelope(&self, session: &CoreSession) -> HookBindingEnvelope {
        HookBindingEnvelope {
            context: CapturedContext::Captured(self.context(session).into()),
            observed: Default::default(),
        }
    }

    fn start(&self, session: &mut CoreSession) {
        events::set_test_root(Some(&self.root));
        if self.provider == ProviderKind::Claude {
            let context = self.context(session);
            let id = context.expected_native_session_id.clone().unwrap();
            session.conversation.clone_from(&id);
            session.resumes = ["claude", "--resume"];
            let path = claude_transcript_path(&self.home, &id, Some(&self.home)).unwrap();
            match self.opened {
                TranscriptStart::Missing => {}
                TranscriptStart::Empty => append(&path, &[]),
                TranscriptStart::Init => {
                    let init = json!({"type": "system", "subtype": "init", "sessionId": id});
                    append(&path, &[init]);
                }
            }
            let payload = json!({"source": context.launch_mode.replace("fresh", "startup"),
                "session_id": id, "transcript_path": path});
            let envelope = self.envelope(session).encode().unwrap();
            let headers = HeaderMap::from_iter([(
                BINDING_HEADER.parse().unwrap(),
                envelope.parse().unwrap(),
            )]);
            let judge = observation_ingress::observe_binding_hook;
            let start = ("SessionStart", Some(id.as_str()));
            let judged = judge("claude", start.0, start.1, start.1, &payload, &headers);
            assert!(!judged.refused_for_test(), "{judged:?}");
            let event = HookEvent {
                provider: "claude".into(),
                kind: HookEventKind::SessionStart,
                payload,
                session_id: id,
                original_context: Some(context),
                ..Default::default()
            };
            readiness::note_hook(
                &event.provider,
                &event.kind,
                &event.session_id,
                &event.payload,
                event.original_context.as_ref(),
                Some(event.received_at),
                false,
            );
            let _ = self.hooks.send(event);
        }
        session.report("idle");
    }

    fn take(&self, session: &mut CoreSession) {
        events::set_test_root(Some(&self.root));
        let prompt = session.typed.last().cloned().unwrap_or_default();
        match self.provider {
            ProviderKind::Codex => self.answer_as_codex(session),
            _ => {
                let id = self.context(session).expected_native_session_id.unwrap();
                let path = claude_transcript_path(&self.home, &id, Some(&self.home)).unwrap();
                let user = json!({"type": "user", "sessionId": id, "timestamp": Utc::now(),
                    "cwd": self.home,
                    "message": {"role": "user", "content": prompt}});
                let answer = json!({"type": "result", "sessionId": id, "result": "답"});
                append(&path, &[user, answer]);
                self.read_by_o(id, path);
            }
        }
        session.report("working");
        session.report("idle");
    }

    fn read_by_o(&self, session_id: String, path: PathBuf) {
        if crate::services::tui_o::writer::host::channel_accepts(self.channel) {
            return;
        }
        let file = std::fs::metadata(&path).unwrap();
        let prefix_hash = format!("{:x}", Sha256::digest(std::fs::read(&path).unwrap()));
        let (dev, ino) = file_identity(&file);
        let cursor = Cursor {
            source: SourceId {
                session_id,
                path,
                dev,
                ino,
            },
            captured_through: file.len(),
            prefix_hash,
            retired: false,
            transition_cleanup: None,
        };
        let store = self.root.join("o_store").join(self.channel.to_string());
        let cursors = store.join("cursor");
        std::fs::create_dir_all(&cursors).unwrap();
        let name = format!("{}.json", source_key(&cursor.source));
        std::fs::write(cursors.join(name), serde_json::to_vec(&cursor).unwrap()).unwrap();
    }

    fn fast_feature(&self, key: &str) -> bool {
        let logical = execution_context("codex", key).unwrap().tmux_session;
        let script = session_temp_path(&logical, "sh");
        let launched = std::fs::read_to_string(script).unwrap();
        let config = std::fs::read_to_string(self.home.join("config.toml")).unwrap_or_default();
        launched.contains("features.fast_mode=true")
            || !(launched.contains("features.fast_mode=false")
                || config.contains("fast_mode = false"))
    }

    fn answer_as_codex(&self, session: &mut CoreSession) {
        let (context, now) = (self.context(session), Utc::now());
        let fresh = || format!("019e660d-4859-7522-9cee-{}", &session.key[..12]);
        let id = context.expected_native_session_id.unwrap_or_else(fresh);
        session.conversation.clone_from(&id);
        let day = self.home.canonicalize().unwrap();
        let day = day.join("sessions/2026/12/24");
        let path = day.join(format!("rollout-2026-12-24T07-00-00-{id}.jsonl"));
        if !path.exists() {
            let header = json!({"timestamp": now, "type": "session_meta", "payload": {
                "id": id, "timestamp": now, "source": "cli", "cwd": self.home,
                "originator": "codex_cli_rs"}});
            append(&path, &[header]);
        }
        if session.typed.len() == 1 {
            let hook = HookSignal {
                event: "session_start".into(),
                source: Some(context.launch_mode.replace("fresh", "startup")),
                transcript_path: Some(path.display().to_string()),
                received_at: now,
                published_at: None,
            };
            let envelope = self.envelope(session);
            let observed = dedupe::observe_codex_hosted_hook(&id, &hook, Some(&envelope));
            assert!(observed.is_some(), "the execution is not registered");
        }
        let typed = session.typed.last().cloned().unwrap_or_default();
        if let Some(chosen) = typed.strip_prefix("/model ") {
            let model = chosen.split(' ').next().unwrap();
            let fast = chosen.ends_with("--speed=fast");
            if fast && !self.fast_feature(&session.key) {
                return self.read_by_o(id, path);
            }
            let tier = ["default", "priority"][usize::from(fast)];
            let settings = json!({"model": model, "service_tier": tier});
            let applied = json!({"type": "thread_settings_applied", "thread_settings": settings});
            append(&path, &[json!({"type": "event_msg", "payload": applied})]);
            return self.read_by_o(id, path);
        }
        let turn = session.typed.len().to_string();
        append(
            &path,
            &[
                json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": turn}}),
                json!({"type": "event_msg", "payload": {"type": "task_complete",
                    "turn_id": turn, "last_agent_message": "답"}}),
            ],
        );
        self.read_by_o(id, path);
    }
}

fn append(path: &Path, lines: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::fs::OpenOptions::new();
    let mut file = file.create(true).append(true).open(path).unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

const OWNER_PORT: OwnerPort = OwnerPort {
    retire_bound: |pool, row, authority| {
        Box::pin(async move {
            assert!(authority.enabled());
            let HostedRecord::Known(record) = &row.record else {
                panic!("{row:?}")
            };
            use crate::services::termination_audit::host_terminate::RetireFailure;
            CoreExecution::of(record)
                .unwrap()
                .close()
                .map_err(|why| RetireFailure::Unconfirmed(format!("{why:?}")))?;
            registry::retire(pool, row, Scope::Ended).await.unwrap();
            Ok(())
        })
    },
};

impl SessionTransitionHost for Rig {
    fn transition_locks(&self) -> &SessionTransitionLocks {
        &self.locks
    }

    fn transition_token_hash(&self) -> &str {
        TOKEN
    }
}

impl HostedTurnPorts for Rig {
    fn hook_events(&self) -> broadcast::Receiver<HookEvent> {
        self.hooks.subscribe()
    }

    fn attach(&self, request: &AttachRequest<'_>) -> Result<bool, String> {
        assert!((request.confirmed)());
        let logical = &request.owner.logical_key;
        dedupe::register_tmux_channel(logical, self.channel);
        let source = observation_ingress::tests::claude;
        let binding = source(request.transcript, request.session_id);
        let publish = dedupe::register_launched_tmux_runtime_binding_under_source_authority;
        assert!(with_tmux_source_authority(logical, |a| publish(a, binding)));
        dedupe::admit_hosted_execution(logical, &request.record.execution_nonce);
        Ok(false)
    }

    fn confirm_bound(
        &self,
        _: &HostedOwner,
        record: &HostedExecution,
        confirmed: Confirmed<'_>,
    ) -> Result<(), String> {
        let gone = || format!("{} is gone", record.execution_nonce);
        confirmed().then_some(()).ok_or_else(gone)
    }

    fn auth_overlay(&self, _: &str) -> Result<ProviderAuthOverlay, String> {
        let mut overlay = ProviderAuthOverlay::default_for(ProviderKind::Claude);
        overlay.home = Some(self.home.clone());
        Ok(overlay)
    }

    fn owner_port(&self) -> OwnerPort {
        OWNER_PORT
    }

    fn child(
        &self,
        turn: &HostedTurn<'_>,
        nonce: &str,
    ) -> Result<Option<Arc<dyn ChildExecution>>, String> {
        match execution_context("claude", nonce)?.launch_mode.as_str() {
            "resume" => child::of(turn, nonce),
            _ => Ok(None),
        }
    }
}

impl CodexHostedPorts for Rig {
    fn attach(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        source: &SourceId,
        confirmed: Confirmed<'_>,
    ) -> Result<bool, String> {
        assert!(confirmed());
        let (id, file) = (source.session_id.as_str(), (source.dev, source.ino));
        let (row, nonce) = (self.row(), &record.execution_nonce);
        let proof = Some((id, source.path.as_path(), file));
        let bound = bind_published_source_pg(&self.pool, &row, owner, nonce, proof);
        Ok(Handle::current().block_on(bound) == Ok(HostedCasOutcome::Written))
    }

    fn confirm_bound(
        &self,
        owner: &HostedOwner,
        record: &HostedExecution,
        confirmed: Confirmed<'_>,
    ) -> Result<(), String> {
        HostedTurnPorts::confirm_bound(self, owner, record, confirmed)
    }

    fn unplaced_lease(&self, _: &HostedOwner) -> Result<UnplacedLease, String> {
        UnplacedLease::try_acquire(self, self.channel.into()).map_err(|_| "busy".into())
    }

    fn save_settings_resume(
        &self,
        record: &HostedExecution,
        native_session: String,
    ) -> Result<String, String> {
        let operation = "settings".to_owned();
        *self.resumes.lock().unwrap() = Some(EffortResume {
            original: None,
            operation: operation.clone(),
            native_session,
            retired_nonce: record.execution_nonce.clone(),
            required: true,
        });
        Ok(operation)
    }

    fn cancel_settings_resume(&self, operation: String) -> Result<(), String> {
        let mut saved = self.resumes.lock().unwrap();
        saved.take_if(|intent| intent.operation == operation);
        Ok(())
    }

    fn effort_resume(&self) -> Result<Option<EffortResume>, String> {
        Ok(self.resumes.lock().unwrap().clone())
    }

    fn owner_port(&self) -> OwnerPort {
        OWNER_PORT
    }
}

fn creates(world: &World) -> usize {
    let create = |call: &&String| matches!(call.as_str(), "terminal.run" | "session.create");
    world.calls.iter().filter(create).count()
}

pub fn everywhere(first: u64) -> impl Iterator<Item = (HostKind, ProviderKind, u64)> {
    let on = |provider: ProviderKind| CORES.map(|kind| (kind, provider.clone()));
    let all = on(ProviderKind::Claude)
        .into_iter()
        .chain(on(ProviderKind::Codex));
    all.zip(first..)
        .map(|((kind, provider), channel)| (kind, provider, channel))
}

fn taken(world: &World) -> Vec<(bool, usize)> {
    let session = |it: &CoreSession| (it.live, it.typed.len());
    world.sessions.iter().map(session).collect()
}

fn remember_destination(channel: u64, parent: Option<u64>) -> &'static str {
    use crate::domain::channel::{ChannelInfo, ChannelKind};
    use crate::domain::ids::ChannelId;
    use crate::services::channel_roles::config_projection::remember_channel_identity;
    let (kind, title) = if parent.is_some() {
        (ChannelKind::Thread, "design-thread")
    } else {
        (ChannelKind::Other, "design")
    };
    remember_channel_identity(&ChannelInfo {
        id: ChannelId::new(channel),
        guild_id: 1,
        name: title.into(),
        parent_id: parent.map(ChannelId::new),
        kind,
        private: false,
        closed: false,
        thread_created: None,
    });
    title
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red_hosted_turn_and_child_thread_launch_uses_registry() {
    for (kind, provider, channel) in everywhere(7_583_101) {
        for parent in [None, Some(7_583_100)] {
            let case = format!("{kind:?} {provider:?} under {parent:?}");
            let rig = Rig::open(kind, provider.clone(), channel, parent).await;
            let title = remember_destination(channel, parent);
            let _node = TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "AGENTDESK_INSTANCE_ID",
                NODE.as_ref(),
            );
            rig.answers();
            assert_eq!(rig.turn(), Ok(()), "{case}");
            let record = rig.record();
            assert_eq!(record.state, HostedState::Bound, "{case}");
            let at = record.location.unwrap();
            let name = format!("adk-{channel}");
            assert_eq!(
                (at.host.as_str(), &at.named_session),
                (kind.as_str(), &name)
            );
            assert_eq!(record.expected.unwrap().root.pid, std::process::id());
            {
                let world = rig.core(kind).world();
                let [session] = &world.sessions[..] else {
                    panic!("{case}: one session")
                };
                assert_eq!(
                    (creates(&world), session.name.as_str()),
                    (1, title),
                    "{case}"
                );
                if kind == HostKind::Rex {
                    assert_eq!(session.labels, provider.display_name());
                    assert_eq!(session.block_label, record.execution_nonce);
                }
                assert_eq!(session.key, record.execution_nonce);
                assert_eq!(session.typed, [rig.typed()], "{case}");
                assert_eq!(session.argv[0], "/bin/sh");
                assert!(session.argv[2].as_str().unwrap().starts_with("exec "));
                assert_eq!(session.cwd, rig.home.to_str().unwrap());
                assert!(session.env["PATH"].is_string());
                if provider == ProviderKind::Codex {
                    let script = session_temp_path(&rig.owner.logical_key, "sh");
                    let still = std::fs::read_to_string(script)
                        .unwrap()
                        .contains("tui.animations=false");
                    assert_eq!(still, kind == HostKind::HerdrCore, "{case}");
                }
                if kind == HostKind::HerdrCore {
                    let mut labels = json!({"adk_op": record.execution_nonce, "where":title,
                        "adk_provider": provider.as_str(), "adk_channel": channel.to_string(),
                        "adk_logical": rig.owner.logical_key});
                    if let Some(parent) = parent {
                        labels["adk_parent"] = json!(parent.to_string());
                    }
                    assert_eq!(session.labels, labels, "{case}");
                }
            }
            assert_eq!(rig.turn(), Ok(()), "{case}: a later prompt");
            assert_eq!(rig.record().execution_nonce, record.execution_nonce);
            {
                let world = rig.core(kind).world();
                assert_eq!(
                    (taken(&world), creates(&world)),
                    (vec![(true, 2)], 1),
                    "{case}"
                );
            }
            if provider == ProviderKind::Codex {
                let native = rig.conversation();
                rig.end(kind);
                let ids = rig
                    .row()
                    .provider_session_ids(&rig.pool)
                    .await
                    .unwrap()
                    .unwrap();
                let selected = ids.raw_provider_session_id.as_deref();
                assert_eq!(selected, Some(native.as_str()), "{case}");
                rig.turn_with(Arc::new(CancelToken::new()), selected)
                    .unwrap();
                assert_eq!(rig.conversation(), native, "{case}");
                assert_eq!(
                    taken(&rig.core(kind).world()),
                    [(false, 2), (true, 1)],
                    "{case}"
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupt_ends_a_session_as_it_ends_its_provider() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    for (kind, provider, channel) in [
        (HostKind::HerdrCore, ProviderKind::Claude, 7_583_105),
        (HostKind::Rex, ProviderKind::Codex, 7_583_106),
    ] {
        let rig = Rig::start(kind, provider.clone(), channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        let runs = rig.root.path().join("runs");
        let program = format!("#!/bin/sh\n: > '{}'\nexec sleep 60\n", runs.display());
        std::fs::write(rig.root.path().join(provider.as_str()), program).unwrap();
        let argv: Vec<String> = {
            let world = rig.core(kind).world();
            serde_json::from_value(world.sessions[0].argv.clone()).unwrap()
        };
        let mut command = std::process::Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .current_dir(&rig.home)
            .process_group(0);
        // SAFETY: `signal` is async-signal-safe and the closure touches no shared state.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let mut session = command.spawn().unwrap();
        let group = -(session.id() as i32);
        let begun = std::time::Instant::now();
        let mut typed = false;
        let ended_by = loop {
            if let Some(status) = session.try_wait().unwrap() {
                break status.signal();
            }
            if begun.elapsed() > WAIT_CAP {
                break None;
            }
            if !typed && runs.exists() {
                typed = unsafe { libc::kill(group, libc::SIGINT) } == 0;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        unsafe { libc::kill(group, libc::SIGKILL) };
        assert_eq!(
            (typed, ended_by),
            (true, Some(libc::SIGINT)),
            "{provider:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_prompt_its_session_lost_goes_to_the_next_session_once() {
    use TranscriptStart::{Empty, Init, Missing};

    let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
    let parent = Some(7_583_110);
    for (kind, provider, channel, parent, opened) in [
        (HostKind::HerdrCore, &claude, 7_583_111, None, Missing),
        (HostKind::Rex, &codex, 7_583_112, None, Missing),
        (HostKind::Rex, &claude, 7_583_113, None, Init),
        (HostKind::HerdrCore, &claude, 7_583_114, parent, Init),
        (HostKind::HerdrCore, &claude, 7_583_115, parent, Empty),
    ] {
        let case = format!("{provider:?} under {parent:?}, transcript first: {opened:?}");
        let mut rig = Rig::open(kind, provider.clone(), channel, parent).await;
        rig.opened = opened;
        rig.swallows();
        assert!(rig.turn().is_err(), "{case}: nothing was delivered");
        assert_eq!(rig.record().state, HostedState::Retired, "{case}");
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{case}");
        assert_eq!(rig.record().state, HostedState::Bound, "{case}");
        let world = rig.core(kind).world();
        for live in [false, true] {
            let prompts: Vec<_> = world
                .sessions
                .iter()
                .filter(|session| session.live == live)
                .flat_map(|session| &session.typed)
                .collect();
            assert_eq!(prompts, [&rig.typed()], "{case}, live={live}");
        }
    }
    for (kind, provider, channel) in everywhere(8_834_261) {
        let case = format!("{kind:?} {provider:?}");
        let rig = Rig::start(kind, provider, channel).await;
        let core = rig.core(kind);
        core.world().program(|session| session.end(Some(1)), |_| {});
        assert!(rig.turn().is_err(), "{case}: the program never started");
        {
            let world = core.world();
            assert_eq!(taken(&world), [(false, 0)], "{case}");
            assert_eq!(creates(&world), 1, "{case}");
        }
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{case}");
        let world = core.world();
        assert_eq!(creates(&world), 2, "{case}");
        assert_eq!(taken(&world), [(false, 0), (true, 1)], "{case}");
        assert_eq!(world.sessions[1].typed, [rig.typed()], "{case}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_conversation_goes_on_after_a_session_that_lost_its_first_prompt() {
    for (kind, channel) in CORES.into_iter().zip(7_583_161..) {
        let rig = Rig::start(kind, ProviderKind::Claude, channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        let conversation = rig.conversation();
        rig.end(kind);
        rig.swallows();
        assert!(rig.turn().is_err(), "{kind:?}: nothing was delivered");
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        assert_eq!(rig.conversation(), conversation, "{kind:?}");
        let world = rig.core(kind).world();
        assert_eq!(
            taken(&world),
            [(false, 1), (false, 1), (true, 1)],
            "{kind:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_create_whose_reply_was_lost_leaves_one_session_with_the_prompt() {
    for (kind, provider, channel) in everywhere(7_583_121) {
        let rig = Rig::start(kind, provider.clone(), channel).await;
        rig.answers();
        rig.core(kind).world().lose_reply = true;
        assert_eq!(rig.turn(), Ok(()), "{kind:?} {provider:?}");
        assert_eq!(
            taken(&rig.core(kind).world()),
            [(true, 1)],
            "{kind:?} {provider:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_its_launch_never_recorded_is_closed_before_the_next_one_starts() {
    for (kind, provider, channel) in everywhere(7_583_131).chain(everywhere(8_834_251)) {
        let case = format!("{kind:?} {provider:?}");
        let rig = Rig::start(kind, provider, channel).await;
        rig.answers();
        rig.core(kind).world().crash = true;
        assert!(rig.turn().is_err(), "{case}: its core is down");
        let left = rig.record();
        assert_eq!(
            (left.state, left.location),
            (HostedState::Pending, None),
            "{case}"
        );
        assert!(rig.turn().is_err(), "{case}: nobody can say what it left");
        assert_eq!(rig.record().execution_nonce, left.execution_nonce, "{case}");
        {
            let world = rig.core(kind).world();
            assert_eq!(creates(&world), 1, "{case}: absence is not proven");
            assert_eq!(taken(&world), [(true, 0)], "{case}");
        }
        rig.lose_temp_files();
        {
            let mut world = rig.core(kind).world();
            world.sessions[0].name = "renamed".into();
            world.down = false;
        }
        if channel >= 8_834_251 {
            rig.core(kind).world().sessions[0].end(None);
        }
        assert_eq!(rig.turn(), Ok(()), "{case}");
        let world = rig.core(kind).world();
        assert_eq!(creates(&world), 2, "{case}: retry after resolution");
        assert_eq!(taken(&world), [(false, 0), (true, 1)], "{case}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovery_leaves_the_session_another_launch_opened_under_the_same_label() {
    let rig = Rig::start(HostKind::Rex, ProviderKind::Claude, 7_583_136).await;
    rig.answers();
    let rex = rig.core(HostKind::Rex);
    rex.world().crash = true;
    assert!(rig.turn().is_err(), "its core is down");
    rex.world().down = false;
    rex.world().sessions[0].key = "foreign".into();
    rex.world().sessions[0].block_label = json!("foreign");
    assert_eq!(rig.turn(), Ok(()));
    assert!(rex.world().sessions[0].live, "another launch's session");
    let world = rex.world();
    let ours = (world.sessions.iter()).filter(|it| it.live && it.key != "foreign");
    let typed: Vec<_> = ours.map(|it| it.typed.clone()).collect();
    assert_eq!(typed, [[PROMPT]]);
    assert_eq!(world.sessions.len(), 2, "looking for it opened a session");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_session_attached_again_that_loses_its_first_prompt_is_not_delivered() {
    for (kind, channel) in CORES.into_iter().zip(7_583_145..) {
        let rig = Rig::start(kind, ProviderKind::Claude, channel).await;
        rig.stop_before_the_prompt(kind);
        rig.swallows();
        assert!(rig.turn().is_err(), "{kind:?}: no turn began");
        assert_eq!(taken(&rig.core(kind).world()), [(false, 1)], "{kind:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_session_that_took_no_prompt_is_attached_again_once_its_start_is_logged() {
    for (kind, channel) in CORES.into_iter().zip(7_583_141..) {
        let rig = Rig::start(kind, ProviderKind::Claude, channel).await;
        let left = rig.stop_before_the_prompt(kind);
        let log = events::log_path(channel).unwrap();
        let logged = std::fs::read(&log).unwrap();
        std::fs::remove_file(&log).unwrap();
        events::forget_channel_for_tests(channel);
        let refused = rig.turn().unwrap_err();
        assert!(
            refused.contains("logged no start yet"),
            "{kind:?}: {refused}"
        );
        assert_eq!(taken(&rig.core(kind).world()), [(true, 0)], "{kind:?}");
        std::fs::write(&log, logged).unwrap();
        events::forget_channel_for_tests(channel);
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        let now = rig.record();
        assert_eq!(
            (now.state, now.execution_nonce),
            (HostedState::Bound, left.execution_nonce)
        );
        assert_eq!(taken(&rig.core(kind).world()), [(true, 1)], "{kind:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_thread_whose_start_came_late_takes_its_first_prompt_once() {
    for (kind, channel) in CORES.into_iter().zip(7_583_171..) {
        let rig = Rig::open(kind, ProviderKind::Claude, channel, Some(7_583_100)).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        let conversation = rig.conversation();
        rig.end(kind);
        let late = rig.stop_before_the_prompt(kind);
        assert_eq!(rig.turn(), Ok(()), "{kind:?}: its start is logged now");
        let now = rig.record();
        assert_eq!(
            (now.state, now.execution_nonce),
            (HostedState::Bound, late.execution_nonce),
            "{kind:?}"
        );
        assert_eq!(rig.conversation(), conversation, "{kind:?}");
        let world = rig.core(kind).world();
        assert_eq!(taken(&world), [(false, 1), (true, 1)], "{kind:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_goes_on_with_the_conversation_its_operator_chose_pg() {
    use crate::db::dispatched_sessions::hosted_execution::resume_plan::{
        self, OperatorSource, OperatorTarget,
    };
    use crate::services::claude::hosted_turn::handoff::operator_claude_root;
    let hc = HostKind::HerdrCore;
    for (provider, channel) in [ProviderKind::Claude, ProviderKind::Codex]
        .into_iter()
        .zip(7_583_181..)
    {
        let rig = Rig::open(hc, provider.clone(), channel, Some(7_583_180)).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        rig.end(hc);
        let (overlay, root) = if provider == ProviderKind::Claude {
            let overlay = HostedTurnPorts::auth_overlay(&rig, &rig.owner.logical_key).unwrap();
            let root = operator_claude_root(&overlay);
            (overlay, root)
        } else {
            let overlay = crate::services::org_schema::overlay_from_tmux_session(
                provider.clone(),
                &rig.owner.logical_key,
            )
            .unwrap();
            let root = restart_intent::operator_codex_root(&overlay);
            (overlay, root)
        };
        let logged = events::binding_events_since(channel, 0).unwrap();
        let (event, source) = logged
            .iter()
            .rev()
            .find_map(|event| match &event.new {
                BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
                    Some((event, source.clone()))
                }
                _ => None,
            })
            .unwrap();
        let (row, retired) = (rig.row().session_id(), rig.record());
        let (clear_generation, clear_token) =
            resume_plan::operator_clear_pg(&rig.pool, &rig.owner, row)
                .await
                .unwrap();
        let target = OperatorTarget {
            owner: rig.owner.clone(),
            predecessor: retired.execution_nonce.clone(),
            source: OperatorSource {
                session_id: source.session_id.clone(),
                path: source.path,
                dev: source.dev,
                ino: source.ino,
                binding_seq: event.seq,
                binding_nonce: event.execution_nonce.clone().unwrap(),
            },
            cwd: rig.home.canonicalize().unwrap().display().to_string(),
            provider_root: root.unwrap(),
            profile: overlay.profile_id,
            clear_generation,
            clear_token,
            launch_nonce: None,
            completed: false,
        };
        let saved = resume_plan::save_operator_target_pg(&rig.pool, row, &retired, &target);
        assert!(saved.await.unwrap(), "{provider:?}");
        assert_eq!(rig.turn(), Ok(()), "{provider:?}");
        assert_eq!(rig.conversation(), source.session_id, "{provider:?}");
        assert_eq!(
            taken(&rig.core(hc).world()),
            [(false, 1), (true, 1)],
            "{provider:?}"
        );
        let used: Vec<bool> = sqlx::query_scalar(
            "SELECT (evidence#>>'{operator_resume,completed}')::boolean
             FROM hosted_resume_targets
             WHERE session_id = $1 AND evidence ? 'operator_resume'",
        )
        .bind(row)
        .fetch_all(&rig.pool)
        .await
        .unwrap();
        assert_eq!(used, [true], "{provider:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_session_that_took_no_prompt_is_replaced_unless_it_works() {
    for (kind, channel) in CORES.into_iter().zip(7_583_151..) {
        let rig = Rig::start(kind, ProviderKind::Codex, channel).await;
        rig.stop_before_the_prompt(kind);
        rig.core(kind).world().sessions[0].report("working");
        let refused = rig.turn().unwrap_err();
        assert!(
            refused.contains("works but sent no hook"),
            "{kind:?}: {refused}"
        );
        assert_eq!(taken(&rig.core(kind).world()), [(true, 0)], "{kind:?}");
        rig.core(kind).world().sessions[0].report("idle");
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        assert_eq!(
            taken(&rig.core(kind).world()),
            [(false, 0), (true, 1)],
            "{kind:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_session_that_waits_for_sign_in_is_kept_and_its_first_prompt_arrives_once() {
    use crate::services::claude_tui::busy_inject::Screen;
    use crate::services::session_host::hosted_run;

    let cases = CORES
        .into_iter()
        .map(|kind| (kind, false))
        .chain([(HostKind::HerdrCore, true)]);
    for ((kind, trust), channel) in cases.zip(7_583_991..) {
        let rig = Rig::start(kind, ProviderKind::Codex, channel).await;
        rig.answers();
        let starts = Program::of(&rig);
        rig.core(kind).world().startup_trust = trust;
        rig.core(kind).world().on_create = Some(Box::new(move |session| {
            starts.start(session);
            if trust {
                session.ask("permission", "");
            } else {
                session.ask("auth", "sign in");
            }
        }));
        for attempt in 0..3 {
            assert!(rig.turn().is_err(), "{kind:?} {attempt}");
            let world = rig.core(kind).world();
            assert_eq!(taken(&world), [(true, 0)], "{kind:?} {attempt}");
        }
        let (_, mut read) = retry_probe::take().expect("the input waits for the answer");
        let mut look = || {
            block_in_place(|| read(|record| hosted_run::of(record)?.asks_approval().ok()).screen())
        };
        assert_eq!(look(), Screen::Blocked, "{kind:?}");
        rig.answers();
        rig.core(kind).world().sessions[0].report("idle");
        assert_eq!(look(), Screen::Ready, "{kind:?}");
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        let world = rig.core(kind).world();
        let typed: Vec<_> = world.sessions.iter().flat_map(|it| &it.typed).collect();
        assert_eq!(typed, [&rig.typed()], "{kind:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_session_that_took_its_prompt_unseen_is_bound_and_not_prompted_again() {
    for (kind, channel) in CORES.into_iter().zip(7_583_161..) {
        let rig = Rig::start(kind, ProviderKind::Codex, channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        let unseen = "UPDATE sessions SET hosted_execution =
                          jsonb_set(hosted_execution, '{state}', '\"pending\"')";
        sqlx::query(unseen).execute(&rig.pool).await.unwrap();
        let refused = rig.turn().unwrap_err();
        assert!(
            refused.contains("already took a prompt; bound now: true"),
            "{refused}"
        );
        assert_eq!(rig.record().state, HostedState::Bound, "{kind:?}");
        assert_eq!(taken(&rig.core(kind).world()), [(true, 1)], "{kind:?}");
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        assert_eq!(taken(&rig.core(kind).world()), [(true, 2)], "{kind:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_ended_by_itself_is_retired_and_only_claude_resumes_it_unasked() {
    for (kind, provider, channel) in everywhere(7_583_171) {
        let case = format!("{kind:?} {provider:?}");
        let resumes = provider == ProviderKind::Claude;
        let rig = Rig::start(kind, provider, channel).await;
        let title = remember_destination(channel, None);
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{case}");
        let conversation = rig.conversation();
        rig.core(kind).world().sessions[0].end(Some(0));
        assert!(rig.turn().is_err(), "{case}: nothing runs to type into");
        assert_eq!(rig.record().state, HostedState::Retired, "{case}");
        assert_eq!(rig.turn(), Ok(()), "{case}");
        assert!(
            rig.core(kind)
                .world()
                .sessions
                .iter()
                .all(|s| s.name == title),
            "{case}"
        );
        assert_eq!(rig.conversation() == conversation, resumes, "{case}");
        assert_eq!(
            taken(&rig.core(kind).world()),
            [(false, 1), (true, 1)],
            "{case}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_shell_a_restarted_server_left_ends_with_its_row() {
    use std::process::{Command, Stdio};

    let cases = ["busy", "beside", "idle", "closed", "refused", "exited"];
    for (case, channel) in cases.into_iter().zip(7_583_181..) {
        let rig = Rig::start(HostKind::Rex, ProviderKind::Claude, channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{case}");
        let busy = case == "busy";
        let script = if busy { "cat >/dev/null" } else { "read held" };
        let mut shell = Command::new("bash")
            .args(["-c", &format!("echo ready; {script}; :")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(shell.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        while busy && HostOs.has_children(shell.id()) == Ok(false) {
            std::thread::yield_now();
        }
        let world = || rig.core(HostKind::Rex).world();
        world().pid = Some(shell.id());
        world().beside = case == "beside";
        world().refuse_destroy = case == "refused";
        world().sessions[0].block_label = json!("shell");
        if case == "closed" {
            let core = CoreExecution::of(&rig.record()).unwrap();
            block_in_place(|| core.end()).unwrap();
            assert!(!world().sessions[0].live, "{case}");
        }
        if case == "exited" {
            world().sessions[0].end(Some(0));
        }
        let mut retired = registry::retire(&rig.pool, &rig.row(), Scope::Ended).await;
        if case == "refused" {
            assert!(retired.is_err() && rig.record().state == HostedState::Bound);
            world().refuse_destroy = false;
            retired = registry::retire(&rig.pool, &rig.row(), Scope::Ended).await;
        }
        let kept = !world().sessions[0].destroyed;
        drop(shell.stdin.take());
        shell.wait().unwrap();
        assert!(retired.is_ok(), "{case}: {retired:?}");
        assert_eq!(rig.record().state, HostedState::Retired, "{case}");
        assert_eq!(kept, ["busy", "beside"].contains(&case), "{case}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_model_changed_on_a_live_session_applies_to_the_next_turn_of_the_conversation() {
    for (kind, channel) in CORES.into_iter().zip(7_583_231..) {
        let mut rig = Rig::start(kind, ProviderKind::Codex, channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        let conversation = rig.conversation();
        (rig.model, rig.fast) = (Some("gpt-5.5"), Some(true));
        for typed in [3, 4] {
            assert_eq!(rig.turn(), Ok(()), "{kind:?}");
            let world = rig.core(kind).world();
            assert_eq!(taken(&world), [(true, typed)], "{kind:?}");
            let command = "/model gpt-5.5 --speed=fast";
            assert_eq!(world.sessions[0].typed[1], command, "{kind:?}");
        }
        rig.model = None;
        assert_eq!(rig.turn(), Ok(()), "{kind:?}: the default model");
        assert_eq!(rig.conversation(), conversation, "{kind:?}");
        let sessions = taken(&rig.core(kind).world());
        assert_eq!(sessions, [(false, 4), (true, 1)], "{kind:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_fast_turned_on_after_an_off_launch_or_a_refusal_still_answers_the_prompt_pg() {
    let cases = [
        (
            "[features]\nfast_mode = false\n",
            None,
            vec![(false, 2), (true, 1)],
        ),
        ("", Some(false), vec![(true, 3)]),
    ];
    for ((config, launched, sessions), channel) in cases.into_iter().zip(7_583_471..) {
        let mut rig = Rig::start(HostKind::HerdrCore, ProviderKind::Codex, channel).await;
        std::fs::write(rig.home.join("config.toml"), config).unwrap();
        rig.fast = launched;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{launched:?}");
        let conversation = rig.conversation();
        rig.fast = Some(true);
        assert_eq!(rig.turn(), Ok(()), "{launched:?}");
        assert_eq!(rig.conversation(), conversation, "{launched:?}");
        let world = rig.core(HostKind::HerdrCore).world();
        assert_eq!(taken(&world), sessions, "{launched:?}");
        let last = world.sessions.last().unwrap();
        assert_eq!(last.typed.last(), Some(&rig.typed()), "{launched:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_model_change_cannot_resume_a_child_after_an_ordinary_exit_pg() {
    let hc = HostKind::HerdrCore;
    let mut rig = Rig::open(hc, ProviderKind::Codex, 7_583_361, Some(7_583_360)).await;
    rig.model = Some("gpt-5.5");
    let _writer = rig.ready_writer();
    rig.answers();
    rig.turn().unwrap();
    let original = rig.conversation();
    rig.core(hc).world().refuse_destroy = true;
    rig.model = None;
    assert!(rig.turn().is_err());
    rig.core(hc).world().refuse_destroy = false;
    rig.model = Some("gpt-5.5");
    rig.turn().unwrap();
    assert_eq!(rig.conversation(), original);
    rig.core(hc).world().sessions[0].end(Some(0));
    assert!(rig.turn().is_err());
    rig.turn().unwrap();
    assert_ne!(rig.conversation(), original);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resume_plan_rejects_stale_owner_target_and_clear_before_effect_pg() {
    use crate::services::hosted_launch::clear_epoch::test_support::{Point, watch};
    let hc = HostKind::HerdrCore;
    for (channel, drift) in (7_583_362..).zip(["owner", "target", "clear"]) {
        let rig = Rig::start(hc, ProviderKind::Claude, channel).await;
        rig.answers();
        rig.turn().unwrap();
        rig.end(hc);
        let pool = rig.pool.clone();
        let key = rig.session_key();
        let path = events::log_path(channel).unwrap();
        let _watch = watch(&rig.owner, Point::Checked, move || {
            block_in_place(|| {
                Handle::current().block_on(async {
                match drift {
                    "owner" => {
                        sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(hosted_execution, '{owner,owner_node}', to_jsonb('replacement'::text)) WHERE session_key = $1")
                            .bind(&key).execute(&pool).await.unwrap();
                    }
                    "target" => {
                        let text = std::fs::read_to_string(&path).unwrap();
                        let mut next: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
                        next["seq"] = (next["seq"].as_u64().unwrap() + 1).into();
                        append(&path, &[next]);
                        events::forget_channel_for_tests(channel);
                    }
                    _ => {
                        let clear = RecentContextBoundary {kind: RecentContextBoundaryKind::Cleared, previous_session: None};
                        record_recent_context_boundary(Some(&pool), &channel.to_string(), &clear).await.unwrap();
                    }
                }
            })
            });
        });
        assert!(rig.turn().is_err(), "{drift}");
        assert_eq!(rig.core(hc).world().sessions.len(), 1, "{drift}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_model_changed_on_a_resting_session_applies_to_the_next_turn_of_the_conversation()
{
    let under = |parent, first| CORES.into_iter().zip(first..).map(move |it| (it, parent));
    let threads = under(Some(7_583_240), 7_583_243);
    for ((kind, channel), parent) in under(None, 7_583_241).chain(threads) {
        let case = format!("{kind:?} under {parent:?}");
        let mut rig = Rig::open(kind, ProviderKind::Claude, channel, parent).await;
        let _writer = rig.ready_writer();
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{case}");
        let conversation = rig.conversation();
        rig.model = Some("opus");
        rig.core(kind).world().sessions[0].status = Some("working");
        assert_eq!(rig.turn(), Ok(()), "{case}");
        assert_eq!(taken(&rig.core(kind).world()), [(true, 2)], "{case}: busy");

        rig.core(kind).world().sessions[0].status = Some("idle");
        assert_eq!(rig.turn(), Ok(()), "{case}");
        assert_eq!(rig.conversation(), conversation, "{case}");
        let sessions = [(false, 2), (true, 1)];
        assert_eq!(taken(&rig.core(kind).world()), sessions, "{case}");
        let script = session_temp_path(&rig.owner.logical_key, "claude-tui.sh");
        let script = std::fs::read_to_string(script).unwrap();
        assert!(script.contains("--model"), "{case}: {script}");
        assert_eq!(rig.turn(), Ok(()), "{case}");
        let sessions = [(false, 2), (true, 2)];
        assert_eq!(
            taken(&rig.core(kind).world()),
            sessions,
            "{case}: the same model"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn core_claude_compact_holds_followup_and_setting_retirement_until_its_output() {
    use crate::services::claude_tui::input::compact::Outcome;
    use crate::services::tui_turn_state::idle_compaction_tests::manual_compaction;
    let mut channel = 7_583_500;
    for (parent, kind) in [None, Some(7_583_499)]
        .into_iter()
        .flat_map(|parent| CORES.map(|kind| (parent, kind)))
    {
        for change in ["text", "effort", "model"] {
            channel += 1;
            let mut rig = Rig::open(kind, ProviderKind::Claude, channel, parent).await;
            let _writer = rig.ready_writer();
            rig.answers();
            assert_eq!(rig.turn(), Ok(()), "{kind:?} {change}");
            let native = rig.conversation();
            let source = claude_transcript_path(&rig.home, &native, Some(&rig.home)).unwrap();
            let before = rig.record();
            let logical = rig.owner.logical_key.clone();
            let host = super::super::hosted_run::of(&before).unwrap();
            rig.swallows();
            assert_eq!(
                block_in_place(|| host.compact(true, &logical, &|| Some(true))),
                Outcome::Sent
            );
            rig.answers();
            match change {
                "effort" => rig.effort = Some("ultra"),
                "model" => rig.model = Some("opus"),
                _ => (),
            }
            assert!(
                rig.turn().is_err(),
                "{kind:?} {change}: compact not finished"
            );
            assert_eq!(rig.record().execution_nonce, before.execution_nonce);
            assert_eq!(
                taken(&rig.core(kind).world()),
                [(true, 2)],
                "{kind:?} {change}"
            );
            append(&source, &manual_compaction());
            assert_eq!(rig.turn(), Ok(()), "{kind:?} {change}");
            assert_eq!(rig.conversation(), native);
            let expected = if change == "text" {
                vec![(true, 3)]
            } else {
                vec![(false, 2), (true, 1)]
            };
            assert_eq!(
                taken(&rig.core(kind).world()),
                expected,
                "{kind:?} {change}"
            );
        }
    }
}

#[test]
fn compact_reobserves_the_execution_under_the_composer_lock_before_sending() {
    use crate::services::claude_tui::input::compact::{Outcome, submit};
    let reads = std::cell::Cell::new(0);
    let observed = || {
        reads.set(reads.get() + 1);
        HostStatusObservation::Silent
    };
    let current = || (reads.get() < 2).then_some(true);
    let ready = || reads.get() < 2;
    let result = submit(
        "fake-compact-recheck",
        observed,
        ready,
        |_, _| panic!("stale compact was sent"),
        &current,
        std::time::Duration::ZERO,
    );
    assert!(matches!(result, Outcome::Refused(_)));
    assert_eq!(reads.get(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_ultra_effort_chosen_on_a_resting_session_restarts_its_conversation() {
    for (kind, channel) in CORES.into_iter().zip(7_583_261..) {
        let mut rig = Rig::start(kind, ProviderKind::Claude, channel).await;
        let _writer = rig.ready_writer();
        rig.answers();
        rig.effort = Some("high");
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        let conversation = rig.conversation();
        for (effort, sessions) in [
            ("ultra", vec![(false, 1), (true, 1)]),
            ("ultra", vec![(false, 1), (true, 2)]),
            ("high", vec![(false, 1), (false, 2), (true, 1)]),
            ("max", vec![(false, 1), (false, 2), (true, 2)]),
        ] {
            rig.effort = Some(effort);
            assert_eq!(rig.turn(), Ok(()), "{kind:?} {effort}");
            assert_eq!(
                taken(&rig.core(kind).world()),
                sessions,
                "{kind:?} {effort}"
            );
            assert_eq!(rig.conversation(), conversation, "{kind:?} {effort}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_first_prompt_whose_hook_was_refused_is_not_a_started_turn() {
    for (kind, channel) in CORES.into_iter().zip(7_583_251..) {
        let rig = Rig::start(kind, ProviderKind::Codex, channel).await;
        let (root, logical) = (rig.root.path().to_owned(), rig.owner.logical_key.clone());
        rig.core(kind).world().on_input = Some(Box::new(move |_| {
            events::set_test_root(Some(&root));
            let refused = events::Proposal {
                channel_id: channel,
                provider: "codex",
                tmux_session: &logical,
                session_id: Some("other"),
                path: "/nowhere",
                replaced: None,
                cause: events::CauseSource::Launch,
                hook: None,
            };
            assert!(events::record_rejected(&refused, "not its own").unwrap());
        }));
        assert!(rig.turn().is_err(), "{kind:?}");
        assert_eq!(taken(&rig.core(kind).world()), [(false, 1)], "{kind:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_conversation_outlives_restart_launches_that_took_no_prompt_until_a_clear() {
    for (kind, channel) in CORES.into_iter().zip(7_583_221..) {
        let rig = Rig::start(kind, ProviderKind::Codex, channel).await;
        let title = remember_destination(channel, None);
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        let conversation = rig.conversation();
        let refused_greeting = || {
            rig.end(kind);
            rig.core(kind).reachable(false);
            assert!(rig.greeting().is_err(), "{kind:?}: its core is away");
            rig.core(kind).reachable(true);
            assert_eq!(rig.record().state, HostedState::Retired, "{kind:?}");
        };
        refused_greeting();
        rig.swallows();
        assert!(rig.turn().is_err(), "{kind:?}: its first prompt was lost");
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        assert_eq!(rig.conversation(), conversation, "{kind:?}");

        refused_greeting();
        let clear = RecentContextBoundary {
            kind: RecentContextBoundaryKind::Cleared,
            previous_session: None,
        };
        let id = channel.to_string();
        let cleared = record_recent_context_boundary(Some(&rig.pool), &id, &clear);
        cleared.await.unwrap();
        assert_eq!(rig.turn(), Ok(()), "{kind:?}");
        assert_ne!(rig.conversation(), conversation, "{kind:?}: a clear");
        assert_eq!(rig.core(kind).world().sessions.last().unwrap().name, title);
        assert_eq!(
            taken(&rig.core(kind).world()),
            [(false, 1), (false, 1), (false, 1), (true, 1)],
            "{kind:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_live_on_another_core_refuses_the_turn_and_settles_no_switch() {
    let rig = Rig::start(HostKind::HerdrCore, ProviderKind::Claude, 7_583_181).await;
    rig.answers();
    assert_eq!(rig.turn(), Ok(()));
    begin_switch(rig.channel, HostKind::Rex, None);
    assert!(rig.turn().is_err());
    assert_eq!(taken(&rig.core(HostKind::HerdrCore).world()), [(true, 1)]);
    assert_eq!(creates(&rig.core(HostKind::Rex).world()), 0);
    assert_eq!(switching(rig.channel), Some(HostKind::Rex));
    assert!(terminals(&rig.pool).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_is_saved_once_the_same_conversation_is_bound_on_the_other_core() {
    for (kind, provider, channel) in everywhere(7_583_191) {
        let case = format!("{kind:?} {provider:?}");
        let other = CORES[usize::from(kind == CORES[0])];
        let rig = Rig::start(kind, provider, channel).await;
        let title = remember_destination(channel, None);
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{case}");
        let conversation = rig.conversation();
        rig.end(kind);
        begin_switch(channel, other, None);
        assert_eq!(rig.greeting(), Ok(()), "{case}");
        let record = rig.record();
        let at = record.location.unwrap();
        assert_eq!(
            (record.state, at.host.as_str()),
            (HostedState::Bound, other.as_str())
        );
        assert_eq!(rig.conversation(), conversation, "{case}");
        assert_eq!(switching(channel), None, "{case}");
        assert_eq!(rig.core(other).world().sessions[0].name, title);
        let saved = [(channel, other.as_str().to_owned())];
        assert_eq!(terminals(&rig.pool).await.unwrap(), saved.into(), "{case}");
        assert_eq!(rig.turn(), Ok(()), "{case}");
        assert_eq!(taken(&rig.core(other).world()), [(true, 2)], "{case}");
        assert_eq!(taken(&rig.core(kind).world()), [(false, 1)], "{case}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_whose_core_opens_nothing_is_dropped_and_the_old_core_goes_on() {
    for (kind, provider, channel) in everywhere(7_583_201) {
        let case = format!("{kind:?} {provider:?}");
        let other = CORES[usize::from(kind == CORES[0])];
        let rig = Rig::start(kind, provider, channel).await;
        rig.answers();
        assert_eq!(rig.turn(), Ok(()), "{case}");
        let conversation = rig.conversation();
        rig.end(kind);
        begin_switch(channel, other, None);
        rig.core(other).reachable(false);
        assert!(rig.greeting().is_err(), "{case}");
        assert_eq!(switching(channel), None, "{case}");
        assert!(terminals(&rig.pool).await.unwrap().is_empty(), "{case}");
        assert_eq!(rig.turn(), Ok(()), "{case}");
        assert_eq!(rig.conversation(), conversation, "{case}");
        assert_eq!(
            taken(&rig.core(kind).world()),
            [(false, 1), (true, 1)],
            "{case}"
        );
        assert!(rig.core(other).world().sessions.is_empty(), "{case}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_queue_owner_submits_the_first_prompt_of_the_session_its_turn_created() {
    for (kind, provider, channel) in everywhere(7_583_211) {
        let case = format!("{kind:?} {provider:?}");
        let rig = Rig::start(kind, provider, channel).await;
        rig.answers();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let note = Arc::clone(&seen);
        let hook = move |lineage, target: Value, _: Value, pane, submit: CreatedSubmit| {
            let nonce = target["execution_nonce"].as_str().unwrap().to_owned();
            note.lock().unwrap().push((lineage, nonce, pane));
            submit(PROMPT.into()).map_err(SubmissionError::into_legacy)
        };
        let guard = install_launch(Box::new(hook));
        let driven = guard.finish(rig.turn(), || "the owner was not asked".to_owned());
        assert_eq!(driven, Ok(()), "{case}");
        let record = rig.record();
        let writer = CoreExecution::of(&record).unwrap().writer();
        let asked = (Lineage::Created, record.execution_nonce, Some(writer));
        assert_eq!(*seen.lock().unwrap(), [asked], "{case}");
        assert_eq!(
            rig.core(kind).world().sessions[0].typed,
            [rig.typed()],
            "{case}"
        );
    }
}

pub mod bind_resume {
    use super::*;
    use crate::services::runtime_store::channel_prefs::{TerminalMove, begin_terminal_move};
    use crate::services::session_host::hosted::external_probe;
    use crate::services::session_host::terminal_switch::{Switch, restore_choices};
    use crate::services::tui_o::cutover::test_override::{ChannelsGuard, force_candidates};
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::writer::activation::ActivationFacts;
    use crate::services::tui_o::writer::binding::ChannelBindingLog;
    use crate::services::tui_o::writer::host::test_io::{Alarms, AnyLease, Posts, TestHost};
    use crate::services::tui_o::writer::host::{self, HostIo, HostParts};
    use crate::services::tui_o::writer::{ProducerObservation, ProducerPresence};

    pub const ID: &str = "019e660d-4859-7522-9cee-114140000001";

    struct WindowHost(Arc<TestHost>);

    impl HostIo for WindowHost {
        type Port = Posts;
        type Lease = AnyLease;
        type Alarms = Alarms;
        type Bindings = ChannelBindingLog;

        fn port(&self) -> impl Future<Output = Arc<Posts>> + Send {
            self.0.port()
        }

        fn lease(&self) -> AnyLease {
            self.0.lease()
        }

        fn alarms(&self) -> Alarms {
            self.0.alarms()
        }

        fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<ChannelBindingLog> {
            Arc::new(ChannelBindingLog::new(channel, provider))
        }

        async fn producer_observation(
            &self,
            channel: u64,
            provider: ShadowProvider,
        ) -> Option<ProducerObservation> {
            let provider = match provider {
                ShadowProvider::Claude => "claude",
                ShadowProvider::Codex => "codex",
            };
            let ended = external_probe::available(channel, provider).await;
            ended.then_some(ProducerObservation {
                presence: ProducerPresence::Absent,
                incarnation: None,
            })
        }

        fn activation_facts(
            &self,
            channel: u64,
            provider: ShadowProvider,
        ) -> impl Future<Output = Result<ActivationFacts, String>> + Send {
            self.0.activation_facts(channel, provider)
        }

        fn intake_busy(&self, channel: u64) -> impl Future<Output = bool> + Send {
            self.0.intake_busy(channel)
        }
    }

    pub struct Writer {
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
        _channels: ChannelsGuard,
    }

    impl Writer {
        async fn start(rig: &Rig) -> Self {
            let (kind, provider) = match rig.provider {
                ProviderKind::Codex => (RuntimeHandoffKind::CodexTui, ShadowProvider::Codex),
                _ => (RuntimeHandoffKind::ClaudeTui, ShadowProvider::Claude),
            };
            let _channels = force_candidates(&[(rig.channel, kind)]);
            let (share, root) = (shared_channels(), rig.root.path().to_owned());
            let io = TestHost::new([]);
            let alarms = io.alarms.clone();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let thread = std::thread::spawn(move || {
                let _channels = share();
                events::set_test_root(Some(&root));
                let mut runtime = tokio::runtime::Builder::new_current_thread();
                runtime.enable_all().build().unwrap().block_on(async {
                    let gate = Arc::new(OwnershipGate::default());
                    gate.acquired();
                    let _hosted = host::start(provider, true, || HostParts {
                        io: Arc::new(WindowHost(io)),
                        runtime_root: Some(root),
                        gate,
                        readiness: host::process_readiness(),
                    });
                    let _ = stopped.await;
                });
            });
            let writer = Self {
                stop: Some(stop),
                thread: Some(thread),
                _channels,
            };
            let ready = async {
                while !o_writer_ready(rig.channel, kind) {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            };
            let ready = tokio::time::timeout(WAIT_CAP, ready).await;
            assert!(ready.is_ok(), "{:?}", alarms.0.lock().unwrap());
            writer
        }
    }

    impl Drop for Writer {
        fn drop(&mut self) {
            drop(self.stop.take());
            crate::test_support::wait::join_within(self.thread.take().unwrap(), WAIT_CAP);
        }
    }

    pub async fn attach_conversation(
        (pool, provider, hash): (&PgPool, &ProviderKind, &str),
        channel: u64,
        folder: &Path,
    ) {
        use crate::db::dispatched_sessions::hosted_execution::{derive, external};
        use crate::services::platform::{
            resolve_self_instance_id_without_config, session_host_label,
        };
        use crate::services::runtime_store::channel_prefs::end_terminal_move;
        let mut owner = owner(&channel.to_string());
        owner.provider = provider.as_str().into();
        owner.discord_token_hash = hash.into();
        owner.logical_key = provider.build_tmux_session_name(&format!("s1e-{channel}"));
        owner.owner_node = resolve_self_instance_id_without_config();
        let key = derive::build_namespaced_session_key(
            hash,
            provider,
            &session_host_label(),
            &owner.logical_key,
        );
        let mut tx = pool.begin().await.unwrap();
        let cwd = folder.to_str().unwrap();
        let native = uuid::Uuid::new_v4().to_string();
        external::register(&mut tx, &owner, &key, cwd, &native, async { Ok(()) })
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        end_terminal_move(pool, channel, Some("rex")).await.unwrap();
    }

    pub async fn outside(
        provider: ProviderKind,
        kind: HostKind,
        channel: u64,
    ) -> (Rig, PathBuf, Writer) {
        let rig = Rig::vacant(kind, provider.clone(), channel, Some(1141400), None).await;
        let mode = || crate::services::session_host::surface_policy::mode(&provider, channel);
        assert_eq!(mode(), Ok(Mode::Stream));
        let path = match provider {
            ProviderKind::Claude => {
                let path = claude_transcript_path(&rig.home, ID, Some(&rig.home)).unwrap();
                append(
                    &path,
                    &[json!({"type":"user","sessionId":ID,"message":{"content":"earlier"}})],
                );
                let cli = rig.root.path().join("claude");
                std::fs::write(cli, "#!/bin/sh\nif [ \"$1\" = agents ]; then echo '[]'; else echo '2.1.0 (Claude Code)'; fi\n").unwrap();
                path
            }
            _ => {
                let day = rig.home.canonicalize().unwrap().join("sessions/2026/12/24");
                let path = day.join(format!("rollout-2026-12-24T07-00-00-{ID}.jsonl"));
                let now = Utc::now();
                append(
                    &path,
                    &[json!({"timestamp":now,"type":"session_meta","payload":{
                    "id":ID,"timestamp":now,"source":"cli","cwd":rig.home,"originator":"codex_cli_rs"}})],
                );
                path
            }
        };
        let mut original = std::process::Command::new("/bin/true").spawn().unwrap();
        let pid = original.id();
        original.wait().unwrap();
        let moved: TerminalMove = serde_json::from_value(json!({
            "host":kind.as_str(),"resume":{"operation":"bind-test","required":true,
            "native_session":ID,"retired_nonce":"","original":{"process":{"pid":pid,"start":"exited"},
            "path":path,"cwd":rig.home,"home":rig.home,"node":NODE}}
        }))
        .unwrap();
        let mut tx = rig.pool.begin().await.unwrap();
        crate::db::dispatched_sessions::hosted_execution::external::register(
            &mut tx,
            &rig.owner,
            &rig.session_key(),
            rig.home.to_str().unwrap(),
            ID,
            async { Ok(()) },
        )
        .await
        .unwrap()
        .unwrap();
        begin_terminal_move(&mut *tx, channel, &moved)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        restore_choices(&rig.pool).await.unwrap();
        assert_eq!(mode(), Ok(Mode::Tui));
        let writer = Writer::start(&rig).await;
        rig.answers();
        (rig, path, writer)
    }

    async fn first(provider: ProviderKind, start: u64) {
        for (kind, channel) in CORES.into_iter().zip(start..) {
            let (rig, _, _writer) = outside(provider.clone(), kind, channel).await;
            assert_eq!(rig.turn(), Ok(()));
            assert_eq!(rig.conversation(), ID);
            assert_eq!(taken(&rig.core(kind).world()), [(true, 1)]);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ordinary_claude_resumes_after_exit() {
        first(ProviderKind::Claude, 1141410).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn first_codex_prompt_once_before_session_start() {
        first(ProviderKind::Codex, 1141415).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn codex_resumes_when_the_server_path_has_no_lsof() {
        let (rig, _, _writer) = outside(ProviderKind::Codex, CORES[0], 1141470).await;
        let set = TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _path = set("PATH", rig.root.path());
        assert_eq!(rig.turn(), Ok(()));
        assert_eq!(rig.conversation(), ID);
        assert_eq!(taken(&rig.core(CORES[0]).world()), [(true, 1)]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reopened_conversation_waits() {
        for (kind, channel) in CORES.into_iter().zip(1141420..) {
            let (rig, path, _writer) = outside(ProviderKind::Codex, kind, channel).await;
            let file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            let mut other = std::process::Command::new("/bin/cat")
                .stdin(std::process::Stdio::piped())
                .stdout(file)
                .spawn()
                .unwrap();
            let refused = rig.turn();
            drop(other.stdin.take());
            other.wait().unwrap();
            assert!(refused.is_err());
            assert!(rig.core(kind).world().sessions.is_empty());
            assert_eq!(rig.turn(), Ok(()));
            assert_eq!(rig.conversation(), ID);
            assert_eq!(taken(&rig.core(kind).world()), [(true, 1)]);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn input_waits_while_the_original_window_runs() {
        for (kind, channel) in CORES.into_iter().zip(1141440..) {
            let (rig, _, _writer) = outside(ProviderKind::Codex, kind, channel).await;
            let mut window = std::process::Command::new("/bin/cat")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut intent = registration(channel).unwrap();
            intent.original.as_mut().unwrap().process =
                crate::services::session_host::process_stamp(window.id()).unwrap();
            begin_switch(channel, kind, Some(intent));
            let refused = rig.turn();
            drop(window.stdin.take());
            window.wait().unwrap();
            assert!(refused.is_err());
            assert!(rig.core(kind).world().sessions.is_empty());
            assert_eq!(rig.turn(), Ok(()));
            assert_eq!(rig.conversation(), ID);
            assert_eq!(taken(&rig.core(kind).world()), [(true, 1)]);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_create_keeps_id() {
        for (kind, provider, channel) in everywhere(1141430) {
            let (rig, _, _writer) = outside(provider, kind, channel).await;
            rig.core(kind).world().crash = true;
            assert!(rig.turn().is_err());
            rig.core(kind).world().down = false;
            assert_eq!(rig.turn(), Ok(()));
            assert_eq!(rig.conversation(), ID);
            assert_eq!(taken(&rig.core(kind).world()), [(false, 0), (true, 1)]);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn terminal_moved_before_the_first_launch_keeps_the_conversation() {
        for (kind, provider, channel) in everywhere(1141450) {
            let (rig, _, _writer) = outside(provider.clone(), kind, channel).await;
            let other = CORES[usize::from(kind == CORES[0])];
            let at = (Some(&rig.pool), &provider, channel);
            let switch = Switch::admit(at, other.label(), None, false).await.unwrap();
            switch.begin(None).await.unwrap().settle(true).await;
            end_switch(channel, false);
            restore_choices(&rig.pool).await.unwrap();
            assert_eq!(rig.turn(), Ok(()));
            assert_eq!(rig.conversation(), ID);
            assert_eq!(taken(&rig.core(other).world()), [(true, 1)]);
            assert!(rig.core(kind).world().sessions.is_empty());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refused_terminal_move_keeps_the_registration() {
        for (kind, channel) in CORES.into_iter().zip(1141460..) {
            let (rig, _, _writer) = outside(ProviderKind::Claude, kind, channel).await;
            let other = CORES[usize::from(kind == CORES[0])];
            let at = (Some(&rig.pool), &rig.provider, channel);
            let switch = Switch::admit(at, other.label(), None, false).await.unwrap();
            switch.begin(None).await.unwrap().settle(false).await;
            end_switch(channel, false);
            restore_choices(&rig.pool).await.unwrap();
            assert_eq!(rig.turn(), Ok(()));
            assert_eq!(rig.conversation(), ID);
            assert_eq!(taken(&rig.core(kind).world()), [(true, 1)]);
        }
    }
}

pub fn finishing_answer(pool: PgPool, record: HostedExecution) -> impl FnOnce() {
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
    let channel = record.owner.channel_id.parse().unwrap();
    let PolicyHost::Hosted { endpoint, .. } = parent_policy(channel) else {
        panic!("no hosted session")
    };
    let kind = endpoint.host;
    let endpoint = crate::services::turn_host::launch_endpoint(endpoint);
    move || {
        let place = Place::new(&pool, (channel, &record.owner), (kind, &endpoint)).unwrap();
        place.settle(false);
    }
}

pub async fn start_session(
    pool: &PgPool,
    launch: HostedLaunchRequest,
    prepare: impl FnOnce(
        &crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation,
    ) -> Result<crate::services::hosted_launch::HostedLaunchCommand, String>
    + Send
    + 'static,
    operator: Option<(
        crate::db::dispatched_sessions::hosted_execution::HostedObservation,
        crate::db::dispatched_sessions::hosted_execution::resume_plan::OperatorResume,
    )>,
) -> Result<HostedLaunchOutcome, HostedLaunchError> {
    use crate::db::dispatched_sessions::hosted_execution::resume_plan;
    use crate::services::hosted_launch::ResumePreparation;

    let preparation = operator.map(|(observed, operator)| ResumePreparation {
        observed,
        plan: resume_plan::Preparation {
            clear_generation: operator.target.clear_generation,
            clear_token: operator.target.clear_token,
            original: None,
            target: None,
            pin: None,
            deadline: chrono::Utc::now() + chrono::TimeDelta::seconds(30),
            profile: operator.target.profile.clone(),
            spent: None,
            operator: Some(operator),
        },
        recheck: Box::new(|_| true),
    });
    let pool = pool.clone();
    tokio::task::spawn_blocking(move || {
        let owner = launch.owner.clone();
        let endpoint = launch.endpoint.clone().unwrap();
        let place = Place::new(
            &pool,
            (launch.channel_id.unwrap(), &owner),
            (HostKind::HerdrCore, &endpoint),
        )
        .unwrap();
        let start = place.starter(None, None).unwrap();
        start(
            launch,
            Box::new(move |incarnation, _| prepare(incarnation)),
            preparation,
        )
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verified_existing_ingress_holds_before_auth_lookup_cleanup_or_launch() {
    use crate::services::provider::cancel_token_claude_interrupt::HOSTED_SETTLEMENT_OVERRIDE;
    use crate::services::tui_prompt_dedupe::binding_context::context_path;
    for (kind, provider, channel) in everywhere(7_583_820) {
        let cancelled = match provider {
            ProviderKind::Codex => crate::services::codex_tui::input::PROMPT_READY_CANCELLED_ERROR,
            _ => crate::services::claude_tui::input::PROMPT_READY_CANCELLED_ERROR,
        };
        let rig = Rig::start(kind, provider, channel).await;
        rig.answers();
        rig.turn().unwrap();
        let record = rig.record();
        let context = context_path(&record.owner.provider, &record.execution_nonce).unwrap();
        let before = std::fs::read(&context).unwrap();
        let sessions = || {
            let world = rig.core(kind).world();
            let left = |it: &CoreSession| {
                let entered = (it.typed.clone(), it.keys.clone());
                (it.name.clone(), it.live, it.destroyed, entered)
            };
            world.sessions.iter().map(left).collect::<Vec<_>>()
        };
        for ended in [false, true] {
            if ended {
                rig.core(kind).world().sessions[0].end(Some(0));
            }
            let untouched = sessions();
            let cancel = Arc::new(CancelToken::new());
            cancel.cancelled.store(true, Ordering::Release);
            let settle = HOSTED_SETTLEMENT_OVERRIDE.replace(true);
            let result = rig.turn_with(cancel, None);
            HOSTED_SETTLEMENT_OVERRIDE.set(settle);
            assert_eq!(result.unwrap_err(), cancelled);
            assert_eq!(sessions(), untouched);
            assert_eq!(std::fs::read(&context).unwrap(), before);
            assert_eq!(rig.record(), record);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verified_preflight_and_archive_fail_before_any_pane_effect_pg() {
    use crate::services::tui_prompt_dedupe::binding_context::context_path;
    let kind = HostKind::HerdrCore;
    let rig = Rig::start(kind, ProviderKind::Codex, 7_583_811).await;
    rig.answers();
    let context = context_path("codex", &"0".repeat(32)).unwrap();
    let contexts = context.parent().unwrap();
    std::fs::create_dir_all(contexts.parent().unwrap()).unwrap();
    std::fs::write(contexts, "").unwrap();

    assert!(rig.turn().is_err(), "the launch context cannot be stored");
    assert_eq!(rig.row().record, HostedRecord::Legacy);
    assert!(rig.core(kind).world().sessions.is_empty());

    std::fs::remove_file(contexts).unwrap();
    assert_eq!(rig.turn(), Ok(()));
    assert_eq!(rig.core(kind).world().sessions.len(), 1);
}

#[cfg(test)]
mod recorded_relay {
    use super::*;
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::services::agy_acp::{
        lifecycle_tests::fake_launch, plan::RecordedStdio, relay::launch::RelayLaunch,
    };

    fn endpoint(rig: &Rig) -> HostedLaunchEndpoint {
        let channel = rig.channel;
        crate::services::turn_host::recorded_endpoint_for_test(channel, channel).unwrap()
    }

    fn relay(rig: &Rig, change: impl FnOnce(&mut RecordedStdio)) -> Arc<RelayLaunch> {
        let core = rig.core(HostKind::HerdrCore);
        let mut plan = RecordedStdio {
            logical_channel: rig.channel,
            core: Some(crate::services::agy_acp::plan::RelayCore {
                endpoint: endpoint(rig),
                witness: Some(core.host().server_witness().unwrap()),
            }),
            owner: rig.owner.clone(),
            identity: SessionIdentityKind::DiscordChannel,
            execution_nonce: uuid::Uuid::new_v4(),
        };
        change(&mut plan);
        let root = rig.root.path();
        Arc::new(
            RelayLaunch::prepare(
                &root.join("ar"),
                plan,
                &fake_launch(root, "pending"),
                "cfg".into(),
                std::path::Path::new("/bin/false"),
            )
            .unwrap(),
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_relay_plan_for_another_owner_kind_or_endpoint_is_refused_before_any_io() {
        let kind = HostKind::HerdrCore;
        let rig = Rig::start(kind, ProviderKind::Antigravity, 7_583_812).await;
        let endpoint = endpoint(&rig);
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1:1/unused")
            .unwrap();
        for case in 0..3 {
            let planned = relay(&rig, |plan| match case {
                0 => plan.owner.logical_key.push_str("-other"),
                1 => plan.identity = SessionIdentityKind::ScheduledSnapshot,
                _ => {
                    let core = plan.core.as_mut().unwrap();
                    core.endpoint.socket_addr.push_str(".other")
                }
            });
            let request = HostedLaunchRequest {
                child: None,
                endpoint: Some(endpoint.clone()),
                owner: rig.owner.clone(),
                channel_id: Some(rig.channel),
                expected_native_session_id: None,
                resume: false,
                resume_start: None,
                provider_root: None,
            };
            let core = HostedLaunch {
                host: kind.as_str().into(),
                endpoint_config_key: endpoint.config_key.clone(),
                socket_addr: endpoint.socket_addr.clone(),
                model: None,
                effort: None,
            };
            let reserved = reserve_alone(
                &pool,
                request,
                Box::new(|_, _| panic!("prepared refused plan")),
                None,
                Some(core),
                &Some(planned),
            )
            .await;
            assert_eq!(
                reserved.err(),
                Some(HostedLaunchError::Unsupported(
                    crate::services::hosted_launch::RELAY_PLAN_DIFFERS
                )),
                "case {case}"
            );
            assert!(rig.core(kind).world().calls.is_empty());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_relay_create_naming_another_server_owner_or_host_never_reaches_the_host() {
        let kind = HostKind::HerdrCore;
        let rig = Rig::start(kind, ProviderKind::Antigravity, 7_583_813).await;
        let planned = relay(&rig, |_| {});
        let plan = planned.plan();
        let nonce = plan.nonce();
        let core = plan.core.as_ref().unwrap();
        let mut other = core.witness.clone().unwrap();
        other.pid += 1;
        let mut endpoint = core.endpoint.clone();
        endpoint.socket_addr.push_str(".other");
        let create = || CreateView {
            endpoint: &core.endpoint,
            label: &plan.owner.logical_key,
            nonce: &nonce,
            cwd: planned.cwd(),
            command: planned.command(),
            witness: core.witness.as_ref().unwrap(),
        };
        for changed in [
            CreateView {
                witness: &other,
                ..create()
            },
            CreateView {
                label: "other",
                ..create()
            },
            CreateView {
                endpoint: &endpoint,
                ..create()
            },
            CreateView {
                nonce: "other",
                ..create()
            },
        ] {
            assert!(planned.admit(changed).is_err());
        }
        assert!(rig.core(kind).world().calls.is_empty());
        planned.admit(create()).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_unstarted_claude_resumes_deliver_the_child_original_once_to_a_fresh_session_pg() {
    let hc = HostKind::HerdrCore;
    let rig = Rig::open(hc, ProviderKind::Claude, 7_583_391, Some(7_583_390)).await;
    rig.answers();
    rig.turn().unwrap();
    let prior = rig.conversation();
    rig.end(hc);
    let retry = |cancel| {
        HostedTurn::with_claimed_child_original(
            rig.channel,
            || Ok((71, 8)),
            || rig.turn_with(cancel, None),
        )
    };
    for resume in [true, true, false] {
        let cancel = Arc::new(CancelToken::new());
        let stop = cancel.clone();
        rig.core(hc).world().on_create = Some(Box::new(move |_| {
            stop.cancelled.store(true, Ordering::Relaxed);
        }));
        assert!(retry(cancel).is_err());
        let session = rig.record();
        let launch = execution_context("claude", &session.execution_nonce).unwrap();
        assert_eq!(launch.expected_native_session_id.unwrap() == prior, resume);
        rig.end(hc);
    }
    rig.answers();
    retry(Arc::new(CancelToken::new())).unwrap();
    assert_ne!(rig.conversation(), prior);
    let world = rig.core(hc).world();
    assert_eq!(
        taken(&world),
        [(false, 1), (false, 0), (false, 0), (false, 0), (true, 1)]
    );
    assert_eq!(world.sessions[4].typed, [PROMPT]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_created_submit_proves_the_attempt_unsent_before_any_core_key_pg() {
    use crate::services::claude_tui::owner_input;
    use crate::services::hosted_launch::clear_epoch::{
        begin_clear,
        test_support::{Point, watch},
    };
    for (channel, (provider, case)) in (75832310..).zip([
        (ProviderKind::Claude, "worker"),
        (ProviderKind::Codex, "worker"),
        (ProviderKind::Claude, "checked"),
        (ProviderKind::Codex, "checked"),
        (ProviderKind::Claude, "commit"),
        (ProviderKind::Codex, "commit"),
        (ProviderKind::Codex, "nonce"),
    ]) {
        let hc = HostKind::HerdrCore;
        let rig = Rig::start(hc, provider.clone(), channel).await;
        rig.answers();
        let owner = rig.owner.clone();
        let (tx, rx) = mpsc::channel();
        let guard = install_launch(Box::new(move |lineage, mut target, _, pane, submit| {
            assert_eq!(lineage, Lineage::Created);
            let attempt = json!({"nonce":target["execution_nonce"],"channel":channel});
            target["_attempt"] = attempt.clone();
            let original = owner.clone();
            let clear = move || {
                drop(begin_clear(
                    &original.provider,
                    &original.discord_token_hash,
                    channel,
                ));
            };
            let _check = if case == "checked" {
                Some(watch(&owner, Point::Checked, clear))
            } else {
                if case == "worker" {
                    clear();
                }
                None
            };
            if case == "nonce" {
                std::fs::write(
                    session_temp_path(&owner.logical_key, "spawn_nonce"),
                    uuid::Uuid::new_v4().simple().to_string(),
                )
                .unwrap();
            }
            let run = move || {
                let (commit, committed) = mpsc::channel();
                let (result, proof) = owner_input::capture_scope(
                    owner.provider,
                    target,
                    channel,
                    Arc::new(move |_| {
                        commit.send(()).unwrap();
                        Err("payload commit refused".into())
                    }),
                    Arc::new(|_, _| Ok(())),
                    Arc::new(|_| Ok(())),
                    || {
                        owner_input::bind_writer(pane.as_deref().unwrap()).unwrap();
                        submit(PROMPT.into()).map_err(SubmissionError::into_legacy)
                    },
                );
                let why = result.as_ref().unwrap_err();
                assert_eq!(
                    committed.try_recv().is_ok(),
                    case == "commit",
                    "{case}: {why}"
                );
                assert!(proof.expect(why).matches_attempt(&attempt));
                tx.send(why.clone()).unwrap();
                result
            };
            if case == "worker" {
                crate::test_support::wait::join_within(std::thread::spawn(run), WAIT_CAP)
            } else {
                run()
            }
        }));
        assert!(
            guard
                .finish(rig.turn(), || "missing submit".into())
                .is_err()
        );
        let why = rx.try_recv().unwrap();
        match case {
            "worker" if provider == ProviderKind::Claude => {
                assert!(why.contains("clear changed"), "{why}")
            }
            "worker" => assert!(why.contains("clear_epoch_changed"), "{why}"),
            "nonce" => assert!(why.contains("Pending execution changed"), "{why}"),
            _ => {}
        }
        let world = rig.core(hc).world();
        assert_eq!(world.sessions.len(), 1);
        assert!(
            world.sessions[0].typed.is_empty() && world.sessions[0].keys.is_empty(),
            "{provider:?} {case}: {why}"
        );
    }
}

impl Rig {
    pub fn pending_claude_clear(&self, kind: HostKind) {
        use events::{BindingCause, CauseSource, Proposal};
        let fresh = uuid::Uuid::new_v4().to_string();
        let path = claude_transcript_path(&self.home, &fresh, Some(&self.home)).unwrap();
        assert!(!path.exists());
        let payload = json!({"source":"clear", "session_id":fresh, "transcript_path":path});
        let hook = HookSignal::from_payload_for_test("session_start", &payload);
        let logical = &self.owner.logical_key;
        with_tmux_source_authority(logical, |_| {
            events::record_pending(&Proposal {
                channel_id: self.channel,
                provider: "claude",
                tmux_session: logical,
                session_id: Some(&fresh),
                path: path.to_str().unwrap(),
                replaced: None,
                cause: CauseSource::Hook(BindingCause::Clear),
                hook: Some(&hook),
            })
            .unwrap();
        });
        let envelope = Program::of(self)
            .envelope(&self.core(kind).world().sessions[0])
            .encode()
            .unwrap();
        let headers =
            HeaderMap::from_iter([(BINDING_HEADER.parse().unwrap(), envelope.parse().unwrap())]);
        let verdict = observation_ingress::observe_binding_hook(
            "claude",
            "SessionStart",
            Some(&fresh),
            Some(&fresh),
            &payload,
            &headers,
        );
        assert!(!verdict.refused_for_test(), "{verdict:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_start_redelivered_before_its_transcript_exists_is_acknowledged_pg() {
    let kind = HostKind::HerdrCore;
    let rig = Rig::start(kind, ProviderKind::Claude, 75832318).await;
    let (start, take) = (Program::of(&rig), Program::of(&rig));
    let core = rig.core(kind);
    core.world().program(
        move |session| {
            start.start(session);
            let path =
                claude_transcript_path(&start.home, &session.conversation, Some(&start.home))
                    .unwrap();
            assert!(!path.exists());
            start.start(session);
        },
        move |session| take.take(session),
    );
    rig.turn().unwrap();
    assert_eq!(rig.record().state, HostedState::Bound);
    let world = core.world();
    assert_eq!(creates(&world), 1);
    assert_eq!(world.sessions[0].typed, [rig.typed()]);
}
