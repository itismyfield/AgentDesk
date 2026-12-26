#![cfg(unix)]

use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
use crate::services::provider_hosting::ForcedHosting;
use crate::services::session_host;
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events as p5};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const NATIVE_ID: &str = "019e660d-4859-7522-9cee-8ba7c4e7c743";
const PROMPT: &str = "canary clear before the first new input\n한글";
const TEST_BOT: &str = "e51-isolated-test-bot";

struct Isolation {
    _dedupe: std::sync::MutexGuard<'static, ()>,
    _live: crate::config_live_reload::TestLiveGuard,
}

pub(in crate::services::discord) struct CanaryFixture {
    pub(in crate::services::discord) shared: Arc<SharedData>,
    pub(in crate::services::discord) old_source: p5::SourceId,
    pub(in crate::services::discord) root: tempfile::TempDir,
    _confirmation: TestConfirmation,
    _database: TestPostgresDb,
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _env: [crate::config::TestEnvVarGuard; 2],
    _host_env: Option<crate::config::TestEnvVarGuard>,
    _binding_env: crate::config::TestEnvVarGuard,
    _hosting: ForcedHosting,
    _isolation: Isolation,
}

impl CanaryFixture {
    pub(in crate::services::discord) async fn new() -> Self {
        Self::build_with_host(None).await
    }

    pub(in crate::services::discord) async fn build_with_host(host: Option<&str>) -> Self {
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
        let hosting = ForcedHosting::install(&config);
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
            source_policy: None,
            resume_start: None,
        };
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
        crate::services::codex_tui::session::install_codex_tui_runtime_binding(
            CANARY_TMUX,
            Some(0),
            dedupe::TuiRuntimeBinding::codex(&native, Some(NATIVE_ID.into()), 0, (None, None)),
        );
        let p5::BindingTarget::Source(old_source) = p5::binding_events_since(CANARY_CHANNEL, 0)
            .unwrap()
            .pop()
            .unwrap()
            .new
        else {
            panic!("missing launch source")
        };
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
            old_source,
            root,
            _confirmation: TestConfirmation::new(CANARY_CHANNEL),
            _database: database,
            _hosts: hosts,
            _env: env,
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

#[tokio::test]
async fn native_codex_clear_commits_the_exact_old_source_end_once_pg() {
    use crate::db::dispatched_sessions::{
        hosted_execution::{HostedState, test_support as host},
        rotation_selector::{SelectorClear, capture_selector_pg, clear_selector_pg},
    };
    use crate::services::discord::shared_state::ChannelOwners;
    use crate::services::tui_o::store::codex_end;
    use crate::services::turn_orchestrator::native_settlement::{
        ClearAck, ClearEvent, ClearFence, ClearHostResult, ClearHostTarget, ClearTargets,
        SelectorExpectation, SelectorResult, boot::ActivationRoot,
    };
    use std::io::Write;

    let fixture = CanaryFixture::build_with_host(Some("codex-clear-proof-node")).await;
    let shared = &fixture.shared;
    let root = fixture.root.path().canonicalize().unwrap();
    let runtime = crate::config::runtime_root().unwrap();
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let namespace = format!("codex/{}", shared.token_hash);
    let active = ActivationRoot::activate(&singleton, &root, &namespace, || Ok(())).unwrap();
    let owners = ChannelOwners::new(active).unwrap();
    let channel = serenity::ChannelId::new(CANARY_CHANNEL);
    let owner = owners.channel(channel.get()).await.unwrap();
    let pool = shared.pg_pool.as_ref().unwrap();
    let last = p5::binding_events_since(channel.get(), 0)
        .unwrap()
        .pop()
        .unwrap();
    let nonce = last.execution_nonce.unwrap();
    let mut execution_owner = host::owner(&channel.get().to_string());
    execution_owner.provider = "codex".into();
    execution_owner
        .discord_token_hash
        .clone_from(&shared.token_hash);
    execution_owner.logical_key = CANARY_TMUX.into();
    execution_owner.owner_node = "codex-clear-proof-node".into();
    execution_owner.runtime_root = session_host::current_tmux_owner_marker();
    let mut execution = host::record(&execution_owner, &nonce, HostedState::Bound);
    execution.expected.as_mut().unwrap().binding_provider = "codex".into();
    let prompt = json!({"type":"response_item","payload":{"type":"message","role":"user",
        "content":[{"type":"input_text","text":PROMPT}]}});
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(&fixture.old_source.path)
            .unwrap(),
        "{prompt}"
    )
    .unwrap();
    let (row, locator): (i64, String) =
        sqlx::query_as("SELECT id, session_key FROM sessions WHERE channel_id=$1")
            .bind(channel.get().to_string())
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE id=$1")
        .bind(row)
        .bind(host::wire(&execution))
        .execute(pool)
        .await
        .unwrap();
    let selector = capture_selector_pg(
        pool,
        row,
        "codex",
        &shared.token_hash,
        &channel.get().to_string(),
        Some((&nonce, Some(NATIVE_ID))),
    )
    .await
    .unwrap()
    .unwrap();
    let target = ClearHostTarget {
        row,
        locator,
        execution: execution.clone(),
    };
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&ProviderKind::Codex);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let (queue, settled) = mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .unwrap()
                .capture_native_clear(&persistence, channel, |_| true)
        })
        .await
        .unwrap();
    let targets = ClearTargets {
        originals: queue.originals(),
        settled,
        markers: queue.markers(),
        ..Default::default()
    };
    let request = uuid::Uuid::new_v4();
    {
        let mut state = owner.lock().await;
        let fence = ClearFence {
            request,
            epoch: state.settlement().epoch(),
            revision: state.settlement().revision(),
            episode: None,
            targets: targets.clone(),
            queue: Some(queue),
            selector: SelectorExpectation::Captured(serde_json::to_value(&selector).unwrap()),
            host: Some(target.clone()),
        };
        state
            .commit_clear(ClearEvent::Fence(Box::new(fence)))
            .await
            .unwrap();
        let permit = state.settlement().clear_permit().unwrap();
        state
            .commit_clear(ClearEvent::Ack(permit, ClearAck::Removed(targets)))
            .await
            .unwrap();
        assert_eq!(
            clear_selector_pg(pool, &selector, request).await.unwrap(),
            SelectorClear::Cleared
        );
        state
            .commit_clear(ClearEvent::Ack(
                permit,
                ClearAck::Selector(SelectorResult::Reset),
            ))
            .await
            .unwrap();
    }
    execution.state = HostedState::Retired;
    sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE id=$1")
        .bind(row)
        .bind(host::wire(&execution))
        .execute(pool)
        .await
        .unwrap();
    let ports = super::native::clear_ports();
    let _transition = shared
        .session_transition_locks
        .acquire(channel)
        .await
        .unwrap();
    assert!(codex_end::read(&runtime, channel.get()).unwrap().is_empty());
    let mut wrong = target.clone();
    wrong.execution.execution_nonce = "another-execution".into();
    assert!(
        (ports.commit_host)(
            shared,
            channel,
            &owner,
            request,
            ClearHostResult::ExactEnd(Box::new(wrong))
        )
        .await
        .is_err()
    );
    assert!(codex_end::read(&runtime, channel.get()).unwrap().is_empty());
    let exact = ClearHostResult::ExactEnd(Box::new(target));
    (ports.commit_host)(shared, channel, &owner, request, exact.clone())
        .await
        .unwrap();
    let records = codex_end::read(&runtime, channel.get()).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].source, fixture.old_source);
    assert_eq!(records[0].execution_nonce, nonce);
    assert_eq!(records[0].binding_seq, last.seq);
    assert!(records[0].successor.is_none());
    (ports.commit_host)(shared, channel, &owner, request, exact)
        .await
        .unwrap();
    assert_eq!(codex_end::read(&runtime, channel.get()).unwrap(), records);
    assert!(
        owner
            .lock()
            .await
            .settlement()
            .clear_fence()
            .unwrap()
            .confirmed()
    );
}
