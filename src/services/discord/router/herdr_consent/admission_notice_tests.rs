//! A durably held input whose consent card cannot be offered tells its author why, once.
use super::*;
use crate::services::discord::router::intake_dispatch as intake;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::atomic::{AtomicUsize, Ordering};

const SOURCE: u64 = 8_917_101;

struct Fixture {
    shared: Arc<SharedData>,
    http: Arc<serenity::Http>,
    state: discord_mock::DiscordMockState,
    server: tokio::task::JoinHandle<()>,
    _config: crate::config::TestEnvVarGuard,
    _routing: crate::config::TestEnvVarGuard,
    _env: crate::config::TestEnvVarGuard,
    _root: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::set_agentdesk_root_for_test(root.path());
        let routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            "disabled".as_ref(),
        );
        let config_path = root.path().join("isolated.yaml");
        std::fs::write(&config_path, "server: {}\n").unwrap();
        let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &config_path,
        );
        let state = discord_mock::DiscordMockState::new();
        let (proxy, _gateway, server) = discord_mock::start(state.clone()).await;
        let http = Arc::new(
            serenity::HttpBuilder::new("isolated-notice-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        Self {
            shared: crate::services::discord::make_shared_data_for_tests(),
            http,
            state,
            server,
            _config: config,
            _routing: routing,
            _env: env,
            _root: root,
        }
    }
    fn deps(&self) -> IntakeDeps<'_> {
        IntakeDeps {
            http: &self.http,
            shared: &self.shared,
            token: "isolated-notice-token",
            cache: None,
            ctx_for_chained_dispatch: None,
        }
    }
    fn queued_in(&self, channel: u64) -> Vec<u64> {
        crate::services::turn_orchestrator::load_channel_pending_queue_checked(
            &ProviderKind::Claude,
            &self.shared.token_hash,
            ChannelId::new(channel),
        )
        .unwrap()
        .0
        .iter()
        .map(|item| item.message_id.get())
        .collect()
    }
    fn notices(&self) -> usize {
        self.state.local_note_posts.load(Ordering::SeqCst)
    }
    async fn live_in(
        &self,
        channel: u64,
        source: u64,
        checkpoints: &Arc<AtomicUsize>,
    ) -> Option<String> {
        let saved = checkpoints.clone();
        let request = IntakeRequest {
            intake_outbox_id: None,
            channel_id: ChannelId::new(channel),
            user_msg_id: MessageId::new(source),
            source_message_ids: vec![MessageId::new(source)],
            busy_followup_retry_user_msg_id: MessageId::new(source),
            request_owner: UserId::new(1),
            request_owner_name: "owner".into(),
            // Distinct text, so the mailbox never folds one source into another as a repeat.
            user_text: format!("original held prompt {source}"),
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            merge_consecutive: false,
            reply_context: None,
            has_reply_boundary: false,
            dm_hint: None,
            turn_kind: crate::services::discord::TurnKind::Foreground,
            preserve_on_cancel: true,
        };
        let submission = IntakeSubmission {
            provider: ProviderKind::Claude,
            request,
            origin: IntakeOrigin::LiveMessage,
            preserve_on_cancel: true,
            has_nonportable_uploads: false,
            attachments: Vec::new(),
            preloaded_uploads: Vec::new(),
            owner: None,
        };
        intake::dispatch_live_text_intake(&self.deps(), submission, move || {
            saved.fetch_add(1, Ordering::SeqCst);
        })
        .await
        .err()
        .map(|error| error.to_string())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn foreign_o_input_waits_for_home() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::cluster::node_registry::SELF_INSTANCE_ID;
    use crate::services::discord::runtime_bootstrap::owner_execution;
    use crate::services::tui_o::{
        channel_policy::BootChannels, cutover::test_override, ownership::execution,
    };

    let mut f = Fixture::new().await;
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    f.shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let local = SELF_INSTANCE_ID
        .get()
        .map_or("notice-local", String::as_str);
    let remote = "notice-remote";
    let configured = discord_mock::CHANNEL_ID + 81;
    let pg_owned = configured + 1;
    let blocked = configured + 2;
    execution::tests::admission(&pool, "claude", pg_owned, remote).await;
    let config = pg_owned_o_config(pg_owned, local);
    let mut actual = Vec::new();
    for (case, channel) in [
        ("configured home", configured),
        ("PG owner", pg_owned),
        ("writer blocked", blocked),
    ] {
        let _boot = match channel {
            id if id == configured => test_override::force_foreign(&[(id, ClaudeTui)], remote),
            id if id == pg_owned => {
                test_override::force_boot(BootChannels::validate(&config).unwrap())
            }
            id => test_override::force_channels(&[(id, ClaudeTui)]),
        };
        if channel == pg_owned {
            owner_execution::prepare(&ProviderKind::Claude, Some(&pool)).await;
        }
        f.state.allow_channel(channel);
        let notices = f.notices();
        let checkpoints = Arc::new(AtomicUsize::new(0));
        let reply = f
            .live_in(channel, SOURCE + channel - configured + 10, &checkpoints)
            .await;
        actual.push((
            case,
            f.notices() - notices,
            checkpoints.load(Ordering::SeqCst),
            f.queued_in(channel),
            reply,
        ));
    }
    drop(f);
    pool.close().await;
    db.drop().await;
    assert_eq!(
        actual,
        vec![
            ("configured home", 0, 0, vec![], None),
            ("PG owner", 0, 0, vec![], None),
            ("writer blocked", 1, 0, vec![], None),
        ]
    );
}

fn pg_owned_o_config(channel: u64, local: &str) -> crate::config::Config {
    serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"enabled": true, "instance_id": local, "gateway_preferred_instance_id": local},
        "agents": [{"id": "pg-owned", "name": "fixture", "channels": {
            "claude": {"id": channel.to_string(), "runtime": "tui"}
        }}],
        "tui_o": {"writer": {"channels": [channel]}}
    }))
    .unwrap()
}
