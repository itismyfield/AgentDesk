//! The effort command through exact sessions lookup, the Input gate and a recording Herdr socket.
#![cfg(unix)]

use crate::services::session_host;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};

use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
};
use crate::services::claude_tui::{
    composer_lock,
    hook_bundle::statusline,
    host_input::{SpyGuard, SpyState},
};
use crate::services::discord::host_defer_gate::tests::map_channel;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, NODE, PANE};
use crate::test_support::wait::{WAIT_CAP, await_within, recv_within};

const CHANNEL: u64 = 7_940_001;

async fn short_wait<F: Future>(command: F) -> F::Output {
    herdr_settings::COMMAND_WAIT
        .scope(Duration::from_millis(250), command)
        .await
}

#[tokio::test]
async fn herdr_settings_wait_is_scoped_to_the_command() {
    use herdr_settings::command_wait;
    let default = Duration::from_secs(45);
    assert_eq!(command_wait(), default);
    short_wait(async {
        assert_eq!(command_wait(), Duration::from_millis(250));
        let concurrent = tokio::spawn(async { command_wait() });
        assert_eq!(concurrent.await.unwrap(), default);
        assert_eq!(command_wait(), Duration::from_millis(250));
    })
    .await;
    assert_eq!(command_wait(), default);
}

/// The pane's native session, unique per test process: its statusline record lives in a
/// directory every test process shares, so a fixed id would read another test's record.
fn native() -> &'static str {
    static NATIVE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NATIVE.get_or_init(|| uuid::Uuid::new_v4().to_string())
}
const READY: &str = "────────────────────────────────────────────────────────────\n❯\u{a0}\n────────────────────────────────────────────────────────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)";
const SELECTOR_2_1_355: &str = "  Effort
                             Faster                             Smarter
                             ────────────────────▲─────────────────────      Ultracode  off
                             low     medium     high     xhigh      max      tab to toggle
  ←/→ to adjust · s to use this session only · enter to save · esc to cancel";
const CONFIRMATION: &str = "Change effort level?\n❯ Yes\n  No\nEnter to confirm · Esc to cancel";
const NEXT_STEP: &str = "같은 명령을 다시 실행해 주세요.";

fn screen(text: &str) -> Value {
    json!({"type":"pane_read", "read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped","format":"text","text":text,"revision":1,"truncated":false}})
}

fn configured_endpoint() -> crate::services::herdr_launch::HerdrLaunchEndpoint {
    use crate::config::session_hosts;
    let _hosts = session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)]);
    let endpoint = session_hosts::herdr_endpoint(CHANNEL).unwrap();
    crate::services::turn_host::launch_endpoint(endpoint)
}

struct Fixture {
    shared: Arc<SharedData>,
    record: std::path::PathBuf,
    logical: String,
    bound: HostedExecution,
    db: crate::db::test_postgres_db::TestPostgresDb,
    source_root: tempfile::TempDir,
}

impl Fixture {
    async fn new(rig: &HerdrRig) -> Self {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        map_channel(&shared, ChannelId::new(CHANNEL), "herdr-effort").await;
        {
            let mut core = shared.core.lock().await;
            let session = core.sessions.get_mut(&ChannelId::new(CHANNEL)).unwrap();
            session.session_id = Some(native().into());
            session.current_path = Some("/work".into());
        }
        shared.settings.write().await.agent = Some("settings-agent".into());
        let logical = ProviderKind::Claude.build_tmux_session_name("herdr-effort");
        std::fs::write(
            session_host::session_temp_path(&logical, "host_kind"),
            "herdr",
        )
        .unwrap();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let source_root = tempfile::tempdir().unwrap();
        use crate::services::tui_prompt_dedupe::binding_context::{
            BindingContext, PreparedIncarnation,
        };
        let ctx: BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","created_at":chrono::Utc::now(),"execution_nonce":nonce,
            "tmux_session":logical,"channel_id":CHANNEL,"owner_runtime_root":"test",
            "host":"herdr","expected_native_session_id":native(),"launch_mode":"fresh",
            "provider_root":source_root.path()
        }))
        .unwrap();
        let prepared = PreparedIncarnation::create(ctx).unwrap();
        std::fs::write(
            session_host::session_temp_path(&logical, "spawn_nonce"),
            &nonce,
        )
        .unwrap();
        rig.run_provider(&prepared.path, false);
        rig.show_panes(&[PANE]);
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: shared.token_hash.clone(),
            channel_id: CHANNEL.to_string(),
            logical_key: logical.clone(),
            owner_node: NODE.into(),
            runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
        };
        let at = configured_endpoint();
        let bound = HostedExecution {
            schema: 1,
            state: HostedState::Bound,
            execution_nonce: nonce.clone(),
            expected: Some(rig.expected(&nonce)),
            location: Some(HostedLocation {
                host: "herdr".into(),
                execution_node: at.execution_node,
                endpoint_config_key: at.config_key,
                socket_addr: at.socket_addr,
                named_session: at.herdr_session,
                pane_id: PANE.into(),
            }),
            source_ref: SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: CHANNEL.to_string(),
                provider: "claude".into(),
                logical_key: logical.clone(),
                execution_nonce: nonce,
                initial_source: None,
                baseline_event_seq: None,
            },
            owner,
        };
        sqlx::query("INSERT INTO agents (id, name) VALUES ('settings-agent','Settings'), ('other-agent','Other')").execute(&pool).await.unwrap();
        let key = crate::services::discord::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &ProviderKind::Claude,
            &logical,
        );
        sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,cwd,agent_id,claude_session_id,hosted_execution) VALUES ($1,'claude','idle','discord_channel',$2,$3,'/work','settings-agent',$4,$5)")
            .bind(key).bind(&shared.token_hash).bind(CHANNEL.to_string()).bind(native()).bind(serde_json::to_value(&bound).unwrap()).execute(&pool).await.unwrap();
        rig.answer("pane.get", json!({"type":"pane_info","pane":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":1,"cwd":"/work","foreground_cwd":"/work"}}));
        rig.answer("pane.read", screen(READY));
        rig.answer_after_send("pane.read", screen(READY));
        let record = statusline::record_path(&statusline::record_dir(), native());
        let _ = std::fs::remove_file(&record);
        let source = source_root.path().join(format!("{}.jsonl", native()));
        crate::services::claude_tui::readiness::test_support::pre_source(&logical, &source);
        Self {
            shared,
            record,
            logical,
            bound,
            db,
            source_root,
        }
    }

    async fn command(&self) -> String {
        self.command_level("high").await
    }

    async fn command_level(&self, level: &str) -> String {
        await_within(
            effort_save_notice(
                &self.shared,
                "test-token",
                ChannelId::new(CHANNEL),
                &ProviderKind::Claude,
                level,
            ),
            WAIT_CAP,
        )
        .await
    }

    fn record_on_confirm(&self, rig: &HerdrRig, value: Value) {
        let path = self.record.clone();
        rig.on_send(move |params| {
            if params["keys"] == json!(["enter"]) {
                let mut value = value.clone();
                if value["written_at"] == "fresh" {
                    value["written_at"] = json!(now());
                }
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, value.to_string()).unwrap();
            }
        });
    }

    async fn finish(self) {
        let _ = std::fs::remove_file(self.record);
        self.shared.pg_pool.as_ref().unwrap().close().await;
        self.db.drop().await;
    }
}

fn typed(sends: &[Value]) -> Vec<&str> {
    sends
        .iter()
        .map(|p| {
            if p["text"].is_string() {
                &p["text"]
            } else {
                &p["keys"][0]
            }
        })
        .map(|v| v.as_str().unwrap())
        .collect()
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn runtime(rig: &HerdrRig, tmux_keys: Arc<AtomicUsize>) -> tokio::runtime::Runtime {
    let at = configured_endpoint();
    let socket = std::path::Path::new(&at.socket_addr);
    let registry = rig.thread_installer(NODE, &at.config_key, socket, &at.herdr_session);
    let install = move || {
        registry();
        std::mem::forget(crate::config::session_hosts::force_for_test(
            Some(NODE),
            &[(CHANNEL, NODE)],
        ));
        std::mem::forget(crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(std::env::temp_dir().join("adk-i7940-no-stop")),
            ),
        ));
        let count = tmux_keys.clone();
        std::mem::forget(SpyGuard::install(SpyState {
            on_send: Some(Box::new(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
            })),
            ..Default::default()
        }));
    };
    install();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(install)
        .build()
        .unwrap()
}

fn settings_env() -> (
    crate::config::TestEnvVarGuard,
    crate::config::TestEnvVarGuard,
) {
    let node = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        std::ffi::OsStr::new(NODE),
    );
    let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &crate::config::runtime_root().unwrap().join("missing.yaml"),
    );
    (config, node)
}

fn hosting() -> impl Drop {
    let mut config = crate::config::Config::default();
    config.providers.insert(
        "claude".into(),
        crate::config::ProviderConfig {
            tui_hosting: Some(true),
            ..Default::default()
        },
    );
    crate::services::provider_hosting::install_provider_hosting_config(&config);
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::services::provider_hosting::install_provider_hosting_config(
                &crate::config::Config::default(),
            );
        }
    }
    Restore
}

#[test]
fn herdr_effort_applies_and_reports_only_fresh_matching_level_pg() {
    let _hosting_lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _env = settings_env();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)]);
    let _hosting = hosting();
    let rig = HerdrRig::start();
    let keys = Arc::new(AtomicUsize::new(0));
    runtime(&rig, keys.clone()).block_on(async {
        let fx = Fixture::new(&rig).await;
        {
            let _e2e =
                crate::services::discord::e2e_control::TestControlGuard::set(true, [CHANNEL]);
            assert!(fx.command().await.contains("E2E"));
            assert!(rig.sends().is_empty());
        }
        fx.record_on_confirm(
            &rig,
            json!({"session_id":native(),"written_at":"fresh","effort":{"level":"high"}}),
        );
        let notice = fx.command().await;
        let reads: Vec<Value> = rig
            .requests()
            .into_iter()
            .filter(|r| r["method"] == "pane.read")
            .collect();
        assert!(
            !reads.is_empty() && reads.iter().all(|r| r["params"]["strip_ansi"] == false),
            "the draft check reads ANSI composer text: {reads:?}"
        );
        assert_eq!(
            keys.load(Ordering::SeqCst),
            0,
            "Herdr never sends tmux keys"
        );
        assert!(
            notice.contains("effort를 `high`로 적용했습니다"),
            "{notice}"
        );
        let sends = rig.sends();
        assert!(sends.iter().all(|p| p["pane_id"] == PANE));
        assert_eq!(typed(&sends), ["/effort high", "enter"]);
        let settings = fx.shared.settings.read().await;
        assert!(settings.channel_relaunch_pending.is_empty());
        assert_eq!(
            settings
                .channel_effort_levels
                .get(&CHANNEL.to_string())
                .map(String::as_str),
            Some("high"),
            "the channel's settings name the level its live pane runs"
        );
        drop(settings);
        assert!(
            !fx.shared
                .overrides
                .session_reset_pending
                .contains(&ChannelId::new(CHANNEL))
        );
        std::fs::remove_file(&fx.record).unwrap();
        rig.on_send(|_| {});
        rig.answer("pane.read", screen(READY));
        let without_receipt = short_wait(fx.command()).await;
        assert!(
            !without_receipt.contains("적용했습니다"),
            "ACK is not application: {without_receipt}"
        );
        fx.finish().await;
    });
}

#[test]
fn herdr_effort_applies_by_value_whatever_the_pane_shows_pg() {
    let _hosting_lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _env = settings_env();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)]);
    let _hosting = hosting();
    let rig = HerdrRig::start();
    runtime(&rig, Arc::new(AtomicUsize::new(0))).block_on(async {
        let fx = Fixture::new(&rig).await;
        let reworded = "  Effort\n  max · xhigh · high · medium · low\n  ← → adjust · enter saves";
        for (level, shown) in [
            ("high", SELECTOR_2_1_355),
            ("low", reworded),
            ("medium", READY),
            ("xhigh", SELECTOR_2_1_355),
            ("max", reworded),
        ] {
            let _ = std::fs::remove_file(&fx.record);
            rig.answer("pane.read", screen(READY));
            rig.answer_after_send("pane.read", screen(shown));
            fx.record_on_confirm(
                &rig,
                json!({"session_id":native(),"written_at":"fresh","effort":{"level":level}}),
            );
            let sent = rig.sends().len();
            let notice = short_wait(fx.command_level(level)).await;
            assert!(
                notice.contains(&format!("effort를 `{level}`로 적용했습니다")),
                "{level}: {notice}"
            );
            let command = format!("/effort {level}");
            assert_eq!(typed(&rig.sends()[sent..]), [command.as_str(), "enter"]);
        }
        fx.finish().await;
    });
}

#[test]
fn herdr_effort_follows_transcript_not_wrapped_footer_pg() {
    with_fast_rig(|rig, _, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            let source = fx.source_root.path().join(format!("{}.jsonl", native()));
            rig.answer("pane.read", screen(READY));
            std::fs::write(&source, format!("{}\n", json!({
                "type":"user","sessionId":native(),"message":{"role":"user","content":"running"}
            }))).unwrap();
            let notice = short_wait(fx.command()).await;
            assert!(!notice.contains("적용했습니다"), "{notice}");
            assert!(rig.sends().is_empty());

            std::fs::write(
                &source,
                format!(
                    "{}\n",
                    json!({
                        "type":"system","subtype":"turn_duration","sessionId":native()
                    })
                ),
            )
            .unwrap();
            let wrapped = READY.replace("(shift+tab to cycle)", "(shift+tab\n  to cycle)");
            rig.answer("pane.read", screen(&wrapped));
            fx.record_on_confirm(
                rig,
                json!({
                    "session_id":native(),"written_at":"fresh","effort":{"level":"high"}
                }),
            );
            let notice = fx.command().await;
            assert!(
                notice.contains("effort를 `high`로 적용했습니다"),
                "{notice}"
            );
            assert_eq!(typed(&rig.sends()), ["/effort high", "enter"]);
            fx.finish().await;
        })
    });
}

#[test]
fn herdr_effort_mismatch_or_stale_record_never_reports_success_pg() {
    let _hosting_lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _env = settings_env();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)]);
    let _hosting = hosting();
    for record in [
        Some(json!({"session_id":native(),"written_at":"fresh","effort":{"level":"low"}})),
        Some(json!({"session_id":native(),"written_at":0.0,"effort":{"level":"high"}})),
        Some(json!({"session_id":"other","written_at":"fresh","effort":{"level":"high"}})),
        Some(json!({"session_id":native(),"written_at":"fresh"})),
        None,
    ] {
        let rig = HerdrRig::start();
        let keys = Arc::new(AtomicUsize::new(0));
        runtime(&rig, keys.clone()).block_on(async {
            let fx = Fixture::new(&rig).await;
            if let Some(value) = record {
                fx.record_on_confirm(&rig, value);
            }
            let notice = short_wait(fx.command()).await;
            assert!(!notice.contains("적용했습니다"), "{notice}");
            assert!(notice.contains("적용 미확인"), "{notice}");
            assert!(notice.ends_with(NEXT_STEP), "{notice}");
            assert_eq!(
                typed(&rig.sends()),
                ["/effort high", "enter"],
                "an idle composer gets no Escape: {notice}"
            );
            assert_eq!(keys.load(Ordering::SeqCst), 0);
            fx.finish().await;
        });
    }
}

#[test]
fn herdr_settings_reject_foreign_channel_cwd_or_agent_before_keys_pg() {
    let _hosting_lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _env = settings_env();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)]);
    let _hosting = hosting();
    for case in [
        "channel", "cwd", "agent", "pane-cwd", "pending", "gate", "modal",
    ] {
        let rig = HerdrRig::start();
        let keys = Arc::new(AtomicUsize::new(0));
        runtime(&rig,keys.clone()).block_on(async {
            let mut fx = Fixture::new(&rig).await;
            let pool = fx.shared.pg_pool.as_ref().unwrap();
            match case {
                "channel" => {fx.bound.owner.channel_id = (CHANNEL+1).to_string(); fx.bound.source_ref.channel = (CHANNEL+1).to_string();},
                "pending" => fx.bound.state = HostedState::Pending,
                "cwd" => {sqlx::query("UPDATE sessions SET cwd='/other'").execute(pool).await.unwrap();},
                "agent" => {sqlx::query("UPDATE sessions SET agent_id='other-agent'").execute(pool).await.unwrap();},
                "pane-cwd" => rig.answer("pane.get",json!({"type":"pane_info","pane":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":1,"cwd":"/other","foreground_cwd":"/other"}})),
                "gate" => {rig.run_provider(&rig.context(&uuid::Uuid::new_v4().simple().to_string()),false);},
                "modal" => rig.answer("pane.read", screen(&format!("{READY}\nAllow / Deny\nEnter to confirm · Esc to cancel"))),
                _ => unreachable!(),
            }
            if matches!(case,"channel"|"pending") {sqlx::query("UPDATE sessions SET hosted_execution=$1").bind(serde_json::to_value(&fx.bound).unwrap()).execute(pool).await.unwrap();}
            let notice = short_wait(fx.command()).await;
            assert!(rig.sends().is_empty(),"{case}: {:?}",rig.sends());
            assert_eq!(keys.load(Ordering::SeqCst),0);
            assert!(!notice.contains("적용했습니다"),"{case}: {notice}");
            assert!(notice.to_ascii_lowercase().contains("pane") || notice.contains("cwd") || notice.contains("agent") || notice.contains("입력") || notice.contains("refused"),"{case}: {notice}");
            fx.finish().await;
        });
    }
}

impl Fixture {
    async fn fast(
        &self,
        rig: &HerdrRig,
        runtime: u64,
        parent: u64,
        before: Option<Value>,
        after: Option<Value>,
    ) -> String {
        let shared = self.shared.clone();
        self.run_fast(rig, before, after, async move {
            super::super::fast_mode::fast_save_notice(
                &shared,
                "test-token",
                ChannelId::new(runtime),
                &ProviderKind::Claude,
                async { ChannelId::new(parent) },
            )
            .await
        })
        .await
    }

    async fn run_fast(
        &self,
        rig: &HerdrRig,
        before: Option<Value>,
        after: Option<Value>,
        command: impl std::future::Future<Output = std::io::Result<String>> + Send + 'static,
    ) -> String {
        let confirms = after.is_some();
        rig.answer_after_send("pane.read", screen(READY));
        let path = self.record.clone();
        rig.on_send(move |params| {
            if params["keys"] == json!(["enter"]) {
                if let Some(mut value) = after.clone() {
                    if value["written_at"] == "fresh" {
                        value["written_at"] = json!(now());
                    }
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(&path, value.to_string()).unwrap();
                }
            }
        });
        self.run_with_before(rig, before, confirms, command).await
    }

    /// Publishes the pre-command record before the first pane read returns to its consumer.
    async fn run_with_before(
        &self,
        rig: &HerdrRig,
        before: Option<Value>,
        confirms: bool,
        command: impl std::future::Future<Output = std::io::Result<String>> + Send + 'static,
    ) -> String {
        use crate::services::session_host::herdr_socket_rig_tests::HerdrRequest;
        let path = self.record.clone();
        let written = std::sync::atomic::AtomicBool::new(false);
        rig.on_reply(move |call| {
            if matches!(call.request, HerdrRequest::PaneRead { .. })
                && !written.swap(true, Ordering::SeqCst)
                && let Some(mut value) = before.clone()
            {
                if value["written_at"] == "fresh" {
                    value["written_at"] = json!(now());
                }
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, value.to_string()).unwrap();
            }
        });
        let task = if confirms {
            tokio::spawn(command)
        } else {
            tokio::spawn(short_wait(command))
        };
        let result = await_within(task, WAIT_CAP)
            .await
            .unwrap()
            .unwrap_or_else(|e| e.to_string());
        rig.on_reply(|_| {});
        result
    }

    async fn assert_fast_preserved(
        &self,
        rig: &HerdrRig,
        keys: &AtomicUsize,
        runtime: u64,
        saved: bool,
    ) {
        let settings = self.shared.settings.read().await;
        assert!(
            settings.channel_fast_mode_reset_pending.is_empty(),
            "no persisted pending reset"
        );
        assert!(settings.channel_relaunch_pending.is_empty());
        assert!(
            self.shared
                .overrides
                .fast_mode_session_reset_pending
                .is_empty()
        );
        assert!(
            self.shared.overrides.session_reset_pending.is_empty(),
            "no pending reset"
        );
        assert_eq!(
            settings.channel_fast_modes.get(&runtime.to_string()),
            Some(&saved),
            "the channel's settings name the mode its live pane runs"
        );
        assert!(
            runtime == CHANNEL
                || settings.channel_fast_modes.get(&CHANNEL.to_string()) == Some(&true),
            "a thread pane leaves its parent's mode"
        );
        assert_eq!(keys.load(Ordering::SeqCst), 0, "no tmux input");
        assert_eq!(
            self.shared.core.lock().await.sessions[&ChannelId::new(runtime)]
                .session_id
                .as_deref(),
            Some(native())
        );
        let bound: Value =
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id=$1")
                .bind(runtime.to_string())
                .fetch_one(self.shared.pg_pool.as_ref().unwrap())
                .await
                .unwrap();
        assert_eq!(
            bound,
            serde_json::to_value(&self.bound).unwrap(),
            "same execution/nonce/pane"
        );
        assert!(
            rig.requests().iter().all(|r| !r["method"]
                .as_str()
                .and_then(|method| method.rsplit('.').next())
                .is_some_and(|operation| matches!(operation, "close" | "create"))),
            "no close/create: {:?}",
            rig.requests()
        );
    }
}

fn with_fast_rig(run: impl FnOnce(&HerdrRig, &Arc<AtomicUsize>, &tokio::runtime::Runtime)) {
    let _hosting_lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _root = crate::config::TestRuntimeRootGuard::new();
    // Statusline records use temp_dir and must not collide with another worker's fixture.
    let _temp =
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("TMPDIR", _root.path());
    let _env = settings_env();
    let _hosting = hosting();
    let rig = HerdrRig::start();
    let keys = Arc::new(AtomicUsize::new(0));
    let rt = runtime(&rig, keys.clone());
    run(&rig, &keys, &rt);
}

#[test]
fn herdr_fast_toggles_native_once_without_reset_pg() {
    with_fast_rig(|rig, keys, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            fx.shared
                .settings
                .write()
                .await
                .channel_fast_modes
                .insert(CHANNEL.to_string(), true);
            for enabled in [false, true] {
                rig.on_send(|_| {});
                let _ = std::fs::remove_file(&fx.record);
                let sent = rig.sends().len();
                let notice = fx
                    .fast(
                        rig,
                        CHANNEL,
                        CHANNEL,
                        Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":enabled})),
                        Some(
                            json!({"session_id":native(),"written_at":"fresh","fast_mode":!enabled}),
                        ),
                    )
                    .await;
                fx.assert_fast_preserved(rig, keys, CHANNEL, !enabled).await;
                assert!(
                    notice.contains(&format!("fast mode를 `{}`로 적용했습니다", !enabled)),
                    "{notice}"
                );
                let sends = rig.sends();
                assert_eq!(
                    sends.len() - sent,
                    2,
                    "one native /fast and Enter: {sends:?}"
                );
                let command = if enabled { "/fast off" } else { "/fast on" };
                assert_eq!(typed(&sends[sent..]), [command, "enter"]);
                assert!(sends[sent..].iter().all(|p| p["pane_id"] == PANE));
            }
            // Direct settings callers use the same runtime pane and also stop before reset storage.
            let shared = fx.shared.clone();
            let sent = rig.sends().len();
            let changed = fx
                .run_fast(
                    rig,
                    Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":false})),
                    Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":true})),
                    async move {
                        super::super::config::update_channel_fast_mode(
                            &shared,
                            "test-token",
                            ChannelId::new(CHANNEL),
                            &ProviderKind::Claude,
                            true,
                            ChannelId::new(CHANNEL),
                        )
                        .await
                        .map(|changed| changed.to_string())
                    },
                )
                .await;
            assert_eq!(changed, "true");
            assert_eq!(rig.sends().len() - sent, 2);
            fx.assert_fast_preserved(rig, keys, CHANNEL, true).await;
            // The initial fresh receipt is not a post-toggle confirmation, even when ACK succeeds.
            let sent = rig.sends().len();
            let notice = fx
                .fast(
                    rig,
                    CHANNEL,
                    CHANNEL,
                    Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":false})),
                    None,
                )
                .await;
            assert!(
                !notice.contains("적용했습니다"),
                "ACK is not application: {notice}"
            );
            assert_eq!(
                rig.sends().len() - sent,
                2,
                "no retry after unconfirmed ACK"
            );
            fx.assert_fast_preserved(rig, keys, CHANNEL, true).await;
            fx.finish().await;
        })
    });
}

impl Fixture {
    async fn restart_dcserver(&self) {
        self.shared.core.lock().await.sessions.clear();
    }

    async fn record_execution(&self, state: HostedState) {
        let mut record = self.bound.clone();
        record.state = state;
        sqlx::query("UPDATE sessions SET hosted_execution=$1")
            .bind(serde_json::to_value(&record).unwrap())
            .execute(self.shared.pg_pool.as_ref().unwrap())
            .await
            .unwrap();
    }

    async fn next_launch(&self) -> (Option<String>, Option<bool>) {
        use super::super::config::{channel_fast_mode_setting, channel_model_and_effort};
        let channel = ChannelId::new(CHANNEL);
        let (_, effort) =
            channel_model_and_effort(&self.shared, &ProviderKind::Claude, channel).await;
        (
            effort,
            channel_fast_mode_setting(&self.shared, channel).await,
        )
    }
}

#[test]
fn herdr_effort_on_a_dormant_channel_runs_from_the_next_message_pg() {
    with_fast_rig(|rig, _, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            fx.record_execution(HostedState::Retired).await;
            for (level, restarted) in [("medium", false), ("high", true)] {
                if restarted {
                    fx.restart_dcserver().await;
                }
                let notice = short_wait(fx.command_level(level)).await;
                assert_eq!(
                    notice,
                    format!("effort를 `{level}`로 저장했습니다. 다음 글부터 적용됩니다.")
                );
                assert_eq!(fx.next_launch().await.0.as_deref(), Some(level));
            }
            assert!(rig.sends().is_empty());
            assert!(
                fx.shared
                    .settings
                    .read()
                    .await
                    .channel_relaunch_pending
                    .is_empty()
            );

            fx.record_execution(HostedState::Bound).await;
            fx.record_on_confirm(
                rig,
                json!({"session_id":native(),"written_at":"fresh","effort":{"level":"low"}}),
            );
            let notice = fx.command_level("low").await;
            assert!(notice.contains("effort를 `low`로 적용했습니다"), "{notice}");
            assert_eq!(typed(&rig.sends()), ["/effort low", "enter"]);
            fx.record_execution(HostedState::Retired).await;
            assert_eq!(fx.next_launch().await.0.as_deref(), Some("low"));
            fx.finish().await;
        })
    });
}

#[test]
fn herdr_fast_on_a_dormant_channel_runs_from_the_next_message_pg() {
    with_fast_rig(|rig, _, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            fx.record_execution(HostedState::Retired).await;
            fx.restart_dcserver().await;
            for enabled in [true, false] {
                let notice = fx.fast(rig, CHANNEL, CHANNEL, None, None).await;
                assert_eq!(
                    notice,
                    format!("fast mode를 `{enabled}`로 저장했습니다. 다음 글부터 적용됩니다.")
                );
                assert_eq!(fx.next_launch().await.1, Some(enabled));
            }
            assert!(rig.sends().is_empty());
            assert!(fx.shared.overrides.session_reset_pending.is_empty());
            assert!(
                fx.shared
                    .settings
                    .read()
                    .await
                    .channel_fast_mode_reset_pending
                    .is_empty()
            );
            fx.finish().await;
        })
    });
}

#[test]
fn herdr_settings_on_a_bound_channel_whose_pane_is_gone_run_from_the_next_message_pg() {
    with_fast_rig(|rig, _, rt| {
        rt.block_on(async {
            let mut fx = Fixture::new(rig).await;
            rig.show_panes(&[]);
            let ours = fx.bound.clone();
            fx.bound.owner.runtime_root = "/adk/other-runtime".into();
            fx.bound.source_ref.runtime_root = "/adk/other-runtime".into();
            fx.record_execution(HostedState::Bound).await;
            let notice = short_wait(fx.command_level("high")).await;
            assert!(notice.contains("effort 적용 미확인"), "{notice}");
            assert_eq!(fx.next_launch().await, (None, None));
            fx.bound = ours;
            fx.record_execution(HostedState::Bound).await;
            for (level, restarted) in [("medium", false), ("high", true)] {
                if restarted {
                    fx.restart_dcserver().await;
                }
                let notice = short_wait(fx.command_level(level)).await;
                assert_eq!(
                    notice,
                    format!("effort를 `{level}`로 저장했습니다. 다음 글부터 적용됩니다.")
                );
            }
            let notice = fx.fast(rig, CHANNEL, CHANNEL, None, None).await;
            assert_eq!(
                notice,
                "fast mode를 `true`로 저장했습니다. 다음 글부터 적용됩니다."
            );
            assert_eq!(fx.next_launch().await, (Some("high".into()), Some(true)));
            assert!(rig.sends().is_empty());
            fx.finish().await;
        })
    });
}

const FAST_PICKER: &str = "↯ Fast mode\n  Fast mode  OFF  $8/$40 per Mtok\nSpace to toggle · Enter to confirm · Esc to cancel";

#[test]
fn herdr_fast_applies_by_value_and_closes_an_unexpected_dialog_pg() {
    with_fast_rig(|rig, keys, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            for (shown, confirms, expected) in [
                (FAST_PICKER, true, &["/fast on", "enter"][..]),
                (FAST_PICKER, false, &["/fast on", "enter", "esc"][..]),
                (READY, false, &["/fast on", "enter"][..]),
            ] {
                let _ = std::fs::remove_file(&fx.record);
                fx.shared
                    .settings
                    .write()
                    .await
                    .channel_fast_modes
                    .insert(CHANNEL.to_string(), false);
                rig.answer("pane.read", screen(READY));
                rig.answer_after_send("pane.read", screen(shown));
                rig.answer_after_key("esc", "pane.read", screen(READY));
                let path = fx.record.clone();
                rig.on_send(move |p| {
                    if confirms && p["keys"] == json!(["enter"]) {
                        let fresh =
                            json!({"session_id":native(),"written_at":now(),"fast_mode":true});
                        std::fs::write(&path, fresh.to_string()).unwrap();
                    }
                });
                let (sent, shared) = (rig.sends().len(), fx.shared.clone());
                let before = json!({"session_id":native(),"written_at":"fresh","fast_mode":false});
                let notice = fx
                    .run_with_before(rig, Some(before), confirms, async move {
                        let parent = async { ChannelId::new(CHANNEL) };
                        super::super::fast_mode::fast_save_notice(
                            &shared,
                            "test-token",
                            ChannelId::new(CHANNEL),
                            &ProviderKind::Claude,
                            parent,
                        )
                        .await
                    })
                    .await;
                assert_eq!(typed(&rig.sends()[sent..]), expected, "{shown}: {notice}");
                assert_eq!(
                    notice.contains("fast mode를 `true`로 적용했습니다"),
                    confirms,
                    "{shown}: {notice}"
                );
                assert_eq!(notice.ends_with(NEXT_STEP), !confirms, "{shown}: {notice}");
                fx.assert_fast_preserved(rig, keys, CHANNEL, confirms).await;
            }
            fx.finish().await;
        })
    });
}

#[test]
fn herdr_first_input_and_effort_never_submit_mixed_content_pg() {
    let _hosting_lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _env = settings_env();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)]);
    let _hosting = hosting();
    let rig = HerdrRig::start();
    runtime(&rig, Arc::new(AtomicUsize::new(0))).block_on(async {
        use crate::services::claude::herdr_turn::{HerdrTurn, owned_prompt_for_tests};
        use crate::services::claude_tui::owner_input::{self, Lineage};
        use crate::services::session_host::herdr_socket_rig_tests::HerdrRequest;
        let fx = Fixture::new(&rig).await;
        crate::services::claude_tui::readiness::test_support::pre_source(
            &fx.logical,
            &crate::config::runtime_root().unwrap().join("not-created.jsonl"),
        );
        rig.answer_after_send("pane.read", screen(READY));
        let submitted = Arc::new(std::sync::Mutex::new((String::new(), Vec::<String>::new())));
        let seen = submitted.clone();
        rig.on_send(move |params| {
            let mut state = seen.lock().unwrap();
            if let Some(text) = params["text"].as_str() {
                state.0.push_str(
                    text.trim_start_matches("\x1b[200~")
                        .trim_end_matches("\x1b[201~"),
                );
            }
            if params["keys"] == json!(["enter"]) {
                let text = std::mem::take(&mut state.0);
                state.1.push(text);
            }
        });
        let (captured_tx, captured_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (literal_tx, literal_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let captured = std::sync::atomic::AtomicBool::new(false);
        rig.on_reply(move |call| {
            if matches!(
                call.request,
                HerdrRequest::PaneRead {
                    strip_ansi: false,
                    ..
                }
            ) && !captured.swap(true, Ordering::SeqCst)
            {
                captured_tx.send(()).unwrap();
                recv_within(&release_rx.lock().unwrap(), WAIT_CAP);
            }
        });
        let done_rx = std::sync::Mutex::new(done_rx);
        let target = session_host::herdr_endpoints().target(&fx.bound).unwrap();
        let _actions = crate::services::claude_tui::host_input::watch_actions(target, move |action| {
            if matches!(action, crate::services::claude_tui::input::TuiInputAction::Literal(text) if text == "/effort high") {
                literal_tx.send(()).unwrap();
                recv_within(&done_rx.lock().unwrap(), WAIT_CAP);
            }
        });
        let record = fx.bound.clone();
        let pool = fx.shared.pg_pool.as_ref().unwrap().clone();
        let prompt = "normal first prompt";
        let normal = tokio::task::spawn_blocking(move || {
            let _launch = owner_input::install_launch(Box::new(move |_, _, _, _, send| {
                send(prompt.into()).map_err(|e| e.into_legacy())
            }));
            let turn = HerdrTurn {
                pool: &pool,
                owner: record.owner.clone(),
                channel_id: CHANNEL,
                endpoint: configured_endpoint(),
                row: None,
                prompt,
                working_dir: "/work",
                session_id: Some(native()),
                force_fresh: false,
                system_prompt: None,
                model: None,
                effort: None,
                fast_mode: None,
                hook_endpoint: None,
                cancel: None,
            };
            let result = owned_prompt_for_tests(
                &turn,
                &record,
                (
                    native(),
                    crate::config::runtime_root()
                        .unwrap()
                        .join("not-created.jsonl"),
                ),
                Lineage::Existing,
            );
            done_tx.send(()).unwrap();
            result
        });
        recv_within(&captured_rx, WAIT_CAP);
        let normal_holds_composer =
            composer_lock::try_with_composer_mutation_lock(&fx.logical, || ()).is_none();
        let shared = fx.shared.clone();
        let command = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(short_wait(effort_save_notice(
                &shared,
                "test-token",
                ChannelId::new(CHANNEL),
                &ProviderKind::Claude,
                "high",
            )))
        });
        await_within(
            async {
                while rig
                    .requests()
                    .iter()
                    .filter(|r| r["method"] == "pane.read")
                    .count()
                    < 2
                {
                    tokio::task::yield_now().await;
                }
            },
            WAIT_CAP,
        )
        .await;
        // With the fence removed, force the reported stale-capture interleaving before releasing.
        if !normal_holds_composer {
            await_within(
                tokio::task::spawn_blocking(move || recv_within(&literal_rx, WAIT_CAP)),
                WAIT_CAP,
            )
            .await
            .unwrap();
        }
        release_tx.send(()).unwrap();
        await_within(normal, WAIT_CAP).await.unwrap().unwrap();
        let notice = await_within(command, WAIT_CAP).await.unwrap();
        assert!(notice.contains("적용 미확인"), "{notice}");
        assert_eq!(
            submitted.lock().unwrap().1,
            [prompt],
            "the first input's pending turn blocks a settings command despite an idle-looking pane"
        );
        fx.finish().await;
    });
}

/// What Herdr answers for a pane whose history outgrew the read: its newest 80 rows, `truncated`.
fn long_history(text: &str) -> Value {
    let mut read = screen(&format!(
        "{}{text}",
        "history\n".repeat(80 - text.lines().count())
    ));
    read["read"]["truncated"] = json!(true);
    read
}

#[test]
fn herdr_effort_on_long_history_names_read_failure_and_closes_dialog_pg() {
    let _hosting_lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _env = settings_env();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)]);
    let _hosting = hosting();
    let rig = HerdrRig::start();
    runtime(&rig, Arc::new(AtomicUsize::new(0))).block_on(async {
        let fx = Fixture::new(&rig).await;
        let mut refused = screen(READY);
        refused["read"]["source"] = json!("visible");
        rig.answer("pane.read", refused);
        let notice = short_wait(fx.command()).await;
        assert!(
            notice.contains("pane 읽기 실패") && notice.contains("read source"),
            "{notice}"
        );
        assert!(rig.sends().is_empty());
        rig.answer("pane.read", long_history(READY));
        rig.answer_after_send("pane.read", long_history(CONFIRMATION));
        rig.answer_after_key("esc", "pane.read", long_history(READY));
        let notice = short_wait(fx.command()).await;
        assert!(
            notice.ends_with(NEXT_STEP) && !notice.contains("남았을 수"),
            "{notice}"
        );
        assert_eq!(
            rig.sends().last().unwrap()["keys"],
            json!(["esc"]),
            "{notice}"
        );
        // The next first input reaches the composer instead of answering a selector.
        let target = session_host::herdr_endpoints().target(&fx.bound).unwrap();
        use crate::services::claude_tui::input::TuiInputAction::{Enter, Literal};
        let plan = [Literal("next prompt".into()), Enter];
        let logical = fx.logical.clone();
        let source = crate::config::runtime_root()
            .unwrap()
            .join("next-input.jsonl");
        crate::services::claude_tui::readiness::test_support::pre_source(&logical, &source);
        let next = tokio::task::spawn_blocking(move || {
            crate::services::claude::herdr_turn::composer::run_ready(
                &logical, &source, &target, &plan, None,
            )
        });
        let next = await_within(next, WAIT_CAP).await.unwrap();
        assert!(
            matches!(
                next,
                crate::services::claude_tui::host_input::InputRun::Applied
            ),
            "{next:?}"
        );
        fx.finish().await;
    });
}
