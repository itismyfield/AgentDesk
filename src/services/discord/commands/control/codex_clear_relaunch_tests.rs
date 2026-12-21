#![cfg(unix)]

use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::claude_tui::hook_server::adoption_retry::DurableKind;
use crate::services::claude_tui::hook_server::observation_ingress::{
    IngressOutcome, observe_binding_hook,
};
use crate::services::codex::{CodexSourceMode, SOURCE_MODE_TEST};
use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
use crate::services::session_host;
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::tui_prompt_dedupe::binding_context::{
    BINDING_HEADER, BindingContext, CapturedContext, HookBindingEnvelope, ObservedHookProcess,
    PreparedIncarnation,
};
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events as p5};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const NATIVE_ID: &str = "019e660d-4859-7522-9cee-8ba7c4e7c743";
const PROMPT: &str = "canary clear before the first new input\n한글";
const TEST_BOT: &str = "e51-isolated-test-bot";

struct SourceMode(Option<CodexSourceMode>);

fn mode_name(mode: CodexSourceMode) -> &'static str {
    match mode {
        CodexSourceMode::Legacy => "legacy",
        CodexSourceMode::Shadow => "shadow",
        CodexSourceMode::Verified => "verified",
        CodexSourceMode::Invalid => "invalid",
    }
}

impl Drop for SourceMode {
    fn drop(&mut self) {
        SOURCE_MODE_TEST.with(|mode| mode.set(self.0));
    }
}

struct Hosting {
    previous: crate::config::Config,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Hosting {
    fn install(config: &crate::config::Config) -> Self {
        let lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let previous = crate::config_live_reload::current()
            .map(|config| (*config).clone())
            .unwrap_or_default();
        crate::services::provider_hosting::install_provider_hosting_config(config);
        Self {
            previous,
            _lock: lock,
        }
    }
}

impl Drop for Hosting {
    fn drop(&mut self) {
        crate::services::provider_hosting::install_provider_hosting_config(&self.previous);
    }
}

struct Isolation {
    _dedupe: std::sync::MutexGuard<'static, ()>,
    _live: crate::config_live_reload::TestLiveGuard,
}

pub(in crate::services::discord) struct CanaryFixture {
    pub(in crate::services::discord) shared: Arc<SharedData>,
    pub(in crate::services::discord) context: BindingContext,
    pub(in crate::services::discord) old_source: p5::SourceId,
    pub(in crate::services::discord) root: tempfile::TempDir,
    _confirmation: TestConfirmation,
    _mode: SourceMode,
    _database: TestPostgresDb,
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _env: [crate::config::TestEnvVarGuard; 2],
    _source_env: crate::config::TestEnvVarGuard,
    _host_env: Option<crate::config::TestEnvVarGuard>,
    _binding_env: crate::config::TestEnvVarGuard,
    _hosting: Hosting,
    _isolation: Isolation,
}

impl CanaryFixture {
    pub(in crate::services::discord) async fn new() -> Self {
        Self::new_with_audit_prefix(0).await
    }

    pub(in crate::services::discord) async fn new_with_audit_prefix(prefix: u64) -> Self {
        Self::build(prefix, CodexSourceMode::Verified).await
    }

    async fn build(prefix: u64, process_mode: CodexSourceMode) -> Self {
        Self::build_with_host(prefix, process_mode, None).await
    }

    pub(in crate::services::discord) async fn build_with_host(
        prefix: u64,
        process_mode: CodexSourceMode,
        host: Option<&str>,
    ) -> Self {
        crate::services::discord::health::test_support::install_runtime_ports_for_tests();
        let environment = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let live = crate::config_live_reload::test_live_guard(environment);
        let host_env = Some(
            crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "AGENTDESK_INSTANCE_ID",
                std::ffi::OsStr::new(host.unwrap_or("")),
            ),
        );
        let dedupe_lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let isolation = Isolation {
            _dedupe: dedupe_lock,
            _live: live,
        };
        let (root, env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
        let hosts = crate::config::session_hosts::force_for_test(None, &[]);
        let workspace = serde_json::to_string(root.path()).unwrap();
        let yaml = format!(
            "server: {{}}\ndiscord:\n  bots:\n    codex: {{token: '{TEST_BOT}', provider: codex}}\nagents:\n  - id: clear-canary\n    name: clear-canary\n    provider: codex\n    channels:\n      codex: {{id: '{CANARY_CHANNEL}', name: adk-codex-tui-e2e, workspace: {workspace}, runtime: tui}}\n"
        );
        let mut config: crate::config::Config = serde_yaml::from_str(&yaml).unwrap();
        config.session_hosts =
            crate::config::session_hosts::with_boot(|boot| boot.unwrap().config().clone());
        fs::write(root.path().join("config.yaml"), &yaml).unwrap();
        let disk = crate::runtime_layout::config_file_path(root.path());
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(disk, &yaml).unwrap();
        let hosting = Hosting::install(&config);
        crate::config_live_reload::install(config);
        assert_eq!(
            crate::services::discord::settings::resolve_workspace(
                serenity::ChannelId::new(CANARY_CHANNEL),
                None,
            ),
            Some(root.path().display().to_string()),
            "boot without a core session resolves the configured workspace",
        );
        assert_eq!(
            crate::services::provider_hosting::resolve_provider_session_selection_with_channel(
                &ProviderKind::Codex,
                true,
                Some(CANARY_CHANNEL),
            )
            .driver,
            crate::services::provider_hosting::ProviderSessionDriver::TuiHosting,
            "the fixture must execute the real direct TUI launch rather than a wrapper",
        );
        dedupe::reset_state_for_tests();
        p5::set_test_root(Some(root.path()));
        let binding_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_TEST_CODEX_BINDING_ROOT",
            root.path(),
        );
        let mode = SourceMode(SOURCE_MODE_TEST.with(|mode| mode.replace(Some(process_mode))));
        let source_env = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_CODEX_DIRECT_TUI_SOURCE_MODE",
            mode_name(process_mode).as_ref(),
        );
        let sessions = root.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: CANARY_TMUX.into(),
            channel_id: Some(CANARY_CHANNEL),
            owner_runtime_root: session_host::current_tmux_owner_marker(),
            host: host.map(str::to_owned),
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: Some(sessions.canonicalize().unwrap()),
            first_prompt_digest: Some(format!("sha256:{:x}", Sha256::digest(PROMPT.as_bytes()))),
            source_policy: Some("verified".into()),
            resume_start: None,
        };
        if prefix > 0 {
            let directory = root.path().join(p5::BINDING_EVENTS_DIR);
            fs::create_dir_all(&directory).unwrap();
            let mut history = String::new();
            for seq in 1..=prefix {
                let record = p5::BindingEvent {
                    seq,
                    channel_id: CANARY_CHANNEL,
                    provider: "codex".into(),
                    tmux_session: CANARY_TMUX.into(),
                    execution_nonce: None,
                    old: None,
                    new: p5::BindingTarget::Rejected {
                        payload_session_id: format!("legacy-audit-{seq}"),
                        payload_transcript_path: None,
                        reason: "legacy audit only".into(),
                    },
                    cause: p5::BindingCause::Unknown,
                    parent_hint: None,
                    evidence: p5::BindingEvidence {
                        hook_event: None,
                        received_at: context.created_at,
                    },
                    committed_at: context.created_at,
                };
                history.push_str(&serde_json::to_string(&record).unwrap());
                history.push('\n');
            }
            fs::write(directory.join(format!("{CANARY_CHANNEL}.log")), history).unwrap();
        }
        let prepared = PreparedIncarnation::create(context.clone()).unwrap();
        crate::services::tmux_common::spawn_markers::stamp_spawn_markers(
            CANARY_TMUX,
            Some(&prepared),
        )
        .unwrap();
        dedupe::register_tmux_channel(CANARY_TMUX, CANARY_CHANNEL);
        let native = context
            .provider_root
            .as_ref()
            .unwrap()
            .join(format!("rollout-{NATIVE_ID}.jsonl"));
        let at = (context.created_at + chrono::Duration::seconds(1)).to_rfc3339();
        let metadata = json!({"type":"session_meta", "timestamp":at, "payload":{
            "id":NATIVE_ID,"timestamp":at,"cwd":root.path(),
            "source":"cli","originator":"codex_cli_rs"}});
        fs::write(&native, format!("{metadata}\n")).unwrap();
        let envelope = HookBindingEnvelope {
            context: CapturedContext::Captured(context.clone().into()),
            observed: ObservedHookProcess::default(),
        };
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
        let payload = json!({"session_id":NATIVE_ID,"transcript_path":native,
            "source":"startup","prompt":PROMPT});
        assert_eq!(
            observe_binding_hook(
                "codex",
                "session-start",
                Some(NATIVE_ID),
                Some(NATIVE_ID),
                &payload,
                &headers,
            ),
            IngressOutcome::Durable(DurableKind::Adopted),
            "the fixture must create its proof through real hook ingress"
        );
        let proof = p5::codex::read_ownership(&context).unwrap();
        assert!(proof.pending.is_empty() && !proof.conflicted);
        let verified = proof.verified.expect("durable verified proof");
        assert_eq!(verified.seq, prefix + 1);
        let old_source = verified.source;
        let database = TestPostgresDb::create().await;
        let pool = database.connect_and_migrate().await;
        let mut shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool));
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
        shared.settings.write().await.provider = ProviderKind::Codex;
        let channel = serenity::ChannelId::new(CANARY_CHANNEL);
        clear_persist_failure_tests::seed_session(&shared, channel).await;
        {
            let mut core = shared.core.lock().await;
            let session = core.sessions.get_mut(&channel).unwrap();
            session.channel_name = Some("adk-codex-tui-e2e".into());
            session.session_id = Some(NATIVE_ID.into());
            session.current_path = Some(root.path().display().to_string());
        }
        let key = crate::services::discord::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &ProviderKind::Codex,
            CANARY_TMUX,
        );
        let channel_text = CANARY_CHANNEL.to_string();
        upsert_hook_session_with_identity_pg(
            shared.pg_pool.as_ref().unwrap(),
            HookSessionUpsert {
                session_key: &key,
                instance_id: Some("clear-canary"),
                agent_id: None,
                provider: "codex",
                status: "idle",
                session_info: None,
                model: None,
                tokens: None,
                cwd: None,
                active_dispatch_id: None,
                thread_channel_id: None,
                channel_id: Some(&channel_text),
                claude_session_id: None,
                raw_provider_session_id: Some(NATIVE_ID),
                turn_start_nonce: None,
                dispatched_origin: false,
            },
            Some(CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: &shared.token_hash,
                channel_id: &channel_text,
            }),
        )
        .await
        .unwrap();
        let alive = Arc::new(AtomicBool::new(true));
        crate::services::session_backend::insert_process_session(
            CANARY_TMUX,
            crate::services::session_backend::SessionHandle::TestProcess {
                pid: 6_845_051,
                alive: alive.clone(),
            },
        );
        Self {
            shared,
            context,
            old_source,
            root,
            _confirmation: TestConfirmation::new(CANARY_CHANNEL),
            _mode: mode,
            _database: database,
            _hosts: hosts,
            _env: env,
            _source_env: source_env,
            _host_env: host_env,
            _binding_env: binding_env,
            _hosting: hosting,
            _isolation: isolation,
        }
    }

    pub(in crate::services::discord) fn scoped_test_env(
        &self,
        key: &'static str,
        value: &std::ffi::OsStr,
    ) -> crate::config::TestEnvVarGuard {
        crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(key, value)
    }

    pub(in crate::services::discord) fn history(&self) -> PathBuf {
        self.root
            .path()
            .join(p5::BINDING_EVENTS_DIR)
            .join(format!("{CANARY_CHANNEL}.log"))
    }

}

impl Drop for CanaryFixture {
    fn drop(&mut self) {
        let _ = crate::services::session_backend::remove_process_session(CANARY_TMUX);
        p5::forget_channel_for_tests(CANARY_CHANNEL);
        p5::set_test_root(None);
        dedupe::reset_state_for_tests();
    }
}

const ISOLATED_CASE: &str = "ADK_DISCORD_COMMAND_TEST_CASE";

pub(super) fn selected_case<T: Copy>(cases: &[(&str, T)]) -> Option<T> {
    let label = std::env::var_os(ISOLATED_CASE)?;
    Some(
        cases
            .iter()
            .find(|(name, _)| label == *name)
            .expect("known test case")
            .1,
    )
}

pub(super) fn assert_case_child(label: &str, command: &mut std::process::Command) {
    let output = command
        .env(ISOLATED_CASE, label)
        .output()
        .expect("run test case");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.lines().any(|line| line
                .starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")),
        "{label}: {}\n{stdout}\n{stderr}",
        output.status
    );
}

pub(in crate::services::discord) async fn settled_owner_observation<T, F, Fut>(
    counter: &str,
    mut observe: F,
    transient: impl Fn(&T) -> bool,
) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let mut retries = 0;
    let observed = tokio::time::timeout(Duration::from_secs(5), async {
        for read in 0..50 {
            let sample = observe().await;
            if !transient(&sample) {
                return Some(sample);
            }
            retries += 1;
            if read + 1 < 50 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        None
    })
    .await;
    eprintln!("{counter}={retries}");
    observed
        .expect("owner observation remained transient past the bounded reread timeout")
        .expect("owner observation remained transient through the bounded reread limit")
}

pub(in crate::services::discord) fn owner_epoch_error<T, E: AsRef<str>>(
    observed: &Result<T, E>,
) -> bool {
    matches!(observed, Err(reason) if reason.as_ref() == "owner_epoch")
}
