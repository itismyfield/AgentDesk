pub use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use crate::services::tui_prompt_dedupe::binding_events as p5;
pub const NODE: &str = "mac-mini";
pub(super) const TERMINATE_TEST_CHILD: &str = "ADK_TERMINATE_TEST_CHILD";
pub(super) fn input_hold_active(nonce: &str) -> bool {
    crate::services::claude::hosted_turn::input_holds()
        .unwrap()
        .iter()
        .any(|(held, _)| held == nonce)
}

pub(super) struct LiveTerminateSwitch(crate::config::Config);

impl LiveTerminateSwitch {
    pub(super) fn new() -> Self {
        assert!(std::env::var_os(TERMINATE_TEST_CHILD).is_some());
        let previous = crate::config_live_reload::current()
            .map(|c| (*c).clone())
            .unwrap_or_default();
        let guard = Self(previous);
        guard.set(Some(true));
        guard
    }

    pub(super) fn set(&self, enabled: Option<bool>) {
        let mut config = self.0.clone();
        config.runtime.session_terminate_enabled = enabled;
        crate::config_live_reload::install(config);
    }
}

impl Drop for LiveTerminateSwitch {
    fn drop(&mut self) {
        crate::config_live_reload::install(self.0.clone());
    }
}

pub fn in_child(path: &str, channel: u64) -> bool {
    let name = path.split_once("::").unwrap().1;
    if let Some(child) = std::env::var_os(TERMINATE_TEST_CHILD) {
        assert_eq!(child, name);
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    let output = child_command(path, channel, home.path()).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.lines().any(|line| line
                .starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")),
        "{name}: {}\n{stdout}\n{stderr}",
        output.status
    );
    eprintln!("isolated child verified: {name}; selected=1");
    false
}

use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, test_support};
use crate::domain::provider::ProviderKind;
use crate::services::session_host::{
    HostKind,
    registry::session_core_rig_tests::{FakeCore, boot_config},
};
pub const EXECUTION: &str = "0123456789abcdef0123456789abcdef";
pub const SINGLE_PANE_TERMINATION: &str = "terminal.kill";

pub struct P11TerminationRig {
    pub core: FakeCore,
    record: HostedExecution,
    channel: u64,
    _screen: crate::config::session_hosts::screen_test_support::Screen,
}
impl P11TerminationRig {
    pub fn boot(channel: u64) -> Self {
        let core = FakeCore::start(HostKind::HerdrCore);
        let mut owner = test_support::owner(&channel.to_string());
        owner.owner_node = NODE.into();
        let mut record = test_support::record(&owner, EXECUTION, HostedState::Bound);
        let _hosts = core.take_over(&mut record, &[]);
        let config = boot_config(
            (NODE, &owner.channel_id, &ProviderKind::Claude),
            core.kind(),
            &[&core],
        );
        crate::config::session_hosts::install(&config).unwrap();
        Self {
            core,
            record,
            channel,
            _screen: crate::config::session_hosts::screen_test_support::Screen::both(channel),
        }
    }

    pub fn thread_installer(&self) -> impl Fn() + Send + Sync + 'static {
        let install = self.core.thread_installer(
            (NODE, &self.record.owner.channel_id, &ProviderKind::Claude),
            &[],
        );
        move || {
            install();
            std::mem::forget(crate::services::hosted_launch::force_writer_accepts(Some(
                true,
            )));
            std::mem::forget(
                crate::services::tui_o::cutover::intake_route::test_probe::answer_with(|_| true),
            );
        }
    }

    pub async fn bind(
        &self,
        pool: &sqlx::PgPool,
        token_hash: &str,
        session_key: &str,
        state: HostedState,
    ) -> LiveSwitches {
        let held = state != HostedState::Retired;
        self.insert(pool, (token_hash, session_key), state, held, true)
            .await
    }

    pub async fn bind_never_attached(
        &self,
        pool: &sqlx::PgPool,
        token_hash: &str,
        session_key: &str,
    ) -> LiveSwitches {
        let pending = HostedState::Pending;
        self.insert(pool, (token_hash, session_key), pending, false, true)
            .await
    }

    pub async fn bind_without_evidence(
        &self,
        pool: &sqlx::PgPool,
        token_hash: &str,
        session_key: &str,
    ) -> LiveSwitches {
        let pending = HostedState::Pending;
        self.insert(pool, (token_hash, session_key), pending, false, false)
            .await
    }

    pub async fn bind_legacy(
        &self,
        pool: &sqlx::PgPool,
        token_hash: &str,
        session_key: &str,
    ) -> LiveSwitches {
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
            .bind(session_key).bind(token_hash).bind(self.channel.to_string())
            .execute(pool).await.unwrap();
        let switches = LiveSwitches(LiveTerminateSwitch::new());
        switches.set_terminate(Some(true));
        switches
    }

    fn record_at_runtime_root(&self, state: HostedState) -> HostedExecution {
        let mut record = self.record.clone();
        record.state = state;
        record.owner.runtime_root = crate::config::runtime_root()
            .expect("a runtime root for the termination fixture")
            .display()
            .to_string();
        record
            .source_ref
            .runtime_root
            .clone_from(&record.owner.runtime_root);
        record
    }

    async fn insert(
        &self,
        pool: &sqlx::PgPool,
        (token_hash, session_key): (&str, &str),
        state: HostedState,
        held: bool,
        evidence: bool,
    ) -> LiveSwitches {
        let logical = session_key.rsplit_once(':').unwrap().1;
        let marker = session_host::session_temp_path(logical, "host_kind");
        std::fs::write(marker, self.core.kind().as_str()).unwrap();
        let provider = session_key.split_once('/').unwrap().0;
        let mut record = self.record_as((token_hash, session_key), state, provider);
        if !evidence {
            record.expected = None;
        }
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, $5, 'idle', 'discord_channel', $2, $3, $4)")
            .bind(session_key).bind(token_hash).bind(self.channel.to_string())
            .bind(serde_json::to_value(&record).unwrap()).bind(provider)
            .execute(pool).await.unwrap();
        if held {
            crate::services::claude::hosted_turn::hold(EXECUTION).unwrap();
        }
        let switches = LiveSwitches(LiveTerminateSwitch::new());
        switches.set_terminate(Some(true));
        switches
    }

    pub fn record(&self, token_hash: &str, session_key: &str) -> HostedExecution {
        self.record_as((token_hash, session_key), HostedState::Bound, "claude")
    }

    pub async fn bind_as(
        &self,
        pool: &sqlx::PgPool,
        (hash, key): (&str, &str),
        state: HostedState,
        provider: &str,
        context: &std::path::Path,
    ) -> LiveSwitches {
        assert!(context.is_file());
        assert_eq!(key.split_once('/').unwrap().0, provider);
        self.bind(pool, hash, key, state).await
    }

    pub fn record_as(
        &self,
        (token_hash, session_key): (&str, &str),
        state: HostedState,
        provider: &str,
    ) -> HostedExecution {
        let logical = session_key.rsplit_once(':').unwrap().1;
        let mut record = self.record_at_runtime_root(state);
        record.owner.provider = provider.into();
        record.owner.discord_token_hash = token_hash.into();
        record.owner.channel_id = self.channel.to_string();
        record.owner.logical_key = logical.into();
        record.expected.as_mut().unwrap().binding_provider = provider.into();
        record.source_ref.provider = provider.into();
        record.source_ref.channel = self.channel.to_string();
        record.source_ref.logical_key = logical.into();
        record
    }

    pub fn writes(&self) -> Vec<(String, String)> {
        self.core
            .world()
            .calls
            .iter()
            .filter(|m| {
                matches!(
                    m.as_str(),
                    "terminal.kill" | "terminal.send" | "terminal.interrupt" | "terminal.keys"
                )
            })
            .map(|m| {
                (
                    m.clone(),
                    self.record.location.as_ref().unwrap().pane_id.clone(),
                )
            })
            .collect()
    }
    pub fn pane_gone(&self) -> bool {
        !self.core.world().sessions[0].live
    }
    pub fn end(&self) {
        self.core.world().sessions[0].end(Some(0));
    }
    pub fn disconnect_after_close(&self) {
        let world = self.core.shared_world();
        self.core.world().before_kill = Some(Box::new(move || {
            let after = world.clone();
            world.lock().unwrap().before_read =
                Some(Box::new(move || after.lock().unwrap().down = true));
        }));
    }
    pub fn pause_end_check(&self) -> EndCheckPause {
        let (arrived, release, hook) = barrier();
        self.core.world().before_kill = Some(hook);
        EndCheckPause { arrived, release }
    }
    pub fn hold_next_write(&self) -> WriteHold {
        let (reached, release, hook) = barrier();
        self.core.world().before_kill = Some(hook);
        WriteHold { reached, release }
    }
}
type Barrier = (
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
    Box<dyn FnOnce() + Send>,
);
fn barrier() -> Barrier {
    let (send, arrived) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    (
        arrived,
        release,
        Box::new(move || {
            let _ = send.send(());
            let _ = wait.recv_timeout(crate::test_support::wait::WAIT_CAP);
        }),
    )
}
pub struct WriteHold {
    pub reached: tokio::sync::oneshot::Receiver<()>,
    pub release: std::sync::mpsc::Sender<()>,
}
pub struct LiveSwitches(LiveTerminateSwitch);

impl LiveSwitches {
    pub fn set_terminate(&self, enabled: Option<bool>) {
        let mut config = self.0.0.clone();
        config.runtime.session_terminate_enabled = enabled;
        crate::config_live_reload::install(config);
    }
}

pub struct EndCheckPause {
    pub arrived: tokio::sync::oneshot::Receiver<()>,
    pub release: std::sync::mpsc::Sender<()>,
}

pub fn claude_launch(record: &HostedExecution, session: &str) -> PreparedIncarnation {
    PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: record.execution_nonce.clone(),
        tmux_session: record.owner.logical_key.clone(),
        channel_id: Some(record.owner.channel_id.parse().unwrap()),
        owner_runtime_root: record.owner.runtime_root.clone(),
        host: Some(record.owner.owner_node.clone()),
        expected_native_session_id: Some(session.into()),
        launch_mode: "fresh".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap()
}

pub fn bind_claude_source(record: &HostedExecution, session: &str, transcript: &std::path::Path) {
    let channel = record.owner.channel_id.parse().unwrap();
    p5::set_test_root(Some(&crate::config::runtime_root().unwrap()));
    let source =
        crate::services::tui_o::shadow::binding_reader::source_id_for(session, transcript).unwrap();
    let now = chrono::Utc::now();
    let event = p5::BindingEvent {
        seq: 1,
        channel_id: channel,
        provider: "claude".into(),
        tmux_session: record.owner.logical_key.clone(),
        execution_nonce: Some(record.execution_nonce.clone()),
        old: None,
        new: p5::BindingTarget::Source(source),
        cause: p5::BindingCause::Startup,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: Some("SessionStart".into()),
            received_at: now,
        },
        committed_at: now,
    };
    let log = p5::log_path(channel).unwrap();
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(log, format!("{}\n", serde_json::to_string(&event).unwrap())).unwrap();
}

pub fn held() -> bool {
    input_hold_active(EXECUTION)
}

pub async fn row(pool: &sqlx::PgPool, session_key: &str) -> Option<(HostedState, String)> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    let lookup = load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(session_key)).await;
    match lookup {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) => Some((record.state, record.execution_nonce)),
            _ => None,
        },
        _ => None,
    }
}

pub fn child_command(path: &str, channel: u64, home: &std::path::Path) -> std::process::Command {
    let name = path.split_once("::").unwrap().1;
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(TERMINATE_TEST_CHILD, name)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .env_remove(crate::services::hosted_admission::ADMISSION_ENV)
        .env(
            crate::services::tui_o::cutover::test_override::CHANNELS_ENV,
            format!("[[{channel},\"claude_tui\"]]"),
        );
    command
}

pub fn is_child() -> bool {
    std::env::var_os(TERMINATE_TEST_CHILD).is_some()
}
