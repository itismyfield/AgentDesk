//! Busy-turn injection behind the real deliver entry: switch, holder and backlog vetoes, the
//! mailbox schedules around them, and a scripted tmux standing in for the pane.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use super::HumanInputRequest;
pub(crate) use super::inject::test_hook as inject_hook;
use super::inject::{self, InjectMode, test_hook};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::SharedData;
use crate::services::discord::health::HealthRegistry;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::ActiveTurnKind;
pub(crate) use test_hook::start_without_gateway;

const BORDER: &str = "────────────────────────────────────────────────────────────";
const FOOTER: &str = "  ⏵⏵ bypass permissions on (shift+tab to cycle)";
const SPINNER: &str = "✻ Thinking… (12s · esc to interrupt)";
const BUSY_TURN: &str = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n\
    {\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"working\"}]}}\n";

const RETIRED_EXECUTOR: &str = "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '@D@/log'\nexit 1\n";

pub(crate) struct HostedPaneRig {
    _registry: crate::services::session_host::herdr_registry::ForcedRegistry,
    _admission: crate::services::herdr_admission::ForcedAdmission,
    peer: crate::services::session_host::herdr_socket_rig_tests::HerdrRig,
    nonce: String,
}

impl HostedPaneRig {
    pub(crate) async fn bind(
        pool: &sqlx::PgPool,
        token: &str,
        provider: &ProviderKind,
        channel: u64,
        session: &str,
    ) -> Self {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
        };
        use crate::services::herdr_admission::{Admission, force_for_test};
        use crate::services::session_host::herdr_socket_rig_tests::{
            HerdrRig, KEY, NODE, PANE, SESSION,
        };
        use crate::services::tui_prompt_dedupe::binding_context::{
            BindingContext, PreparedIncarnation,
        };
        let peer = HerdrRig::start();
        let root = crate::config::runtime_root().expect("isolated fixture root");
        let owner = HostedOwner {
            provider: provider.as_str().into(),
            discord_token_hash: token.into(),
            channel_id: channel.to_string(),
            logical_key: session.into(),
            owner_node: NODE.into(),
            runtime_root: root.display().to_string(),
        };
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let context = BindingContext {
            schema: 1,
            provider: owner.provider.clone(),
            created_at: chrono::Utc::now(),
            execution_nonce: nonce.clone(),
            tmux_session: session.into(),
            channel_id: Some(channel),
            owner_runtime_root: root.display().to_string(),
            host: None,
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        };
        let context = PreparedIncarnation::create(context).unwrap();
        peer.run_provider(&context.path, false);
        let mut expected = peer.expected(&nonce);
        expected.binding_provider = owner.provider.clone();
        let mut record = HostedExecution::pending(
            owner.clone(),
            nonce.clone(),
            SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: owner.channel_id.clone(),
                provider: owner.provider.clone(),
                logical_key: owner.logical_key.clone(),
                execution_nonce: nonce.clone(),
                initial_source: None,
                baseline_event_seq: None,
            },
        );
        record.state = HostedState::Bound;
        record.location = Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: peer.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        });
        record.expected = Some(expected);
        let host_kind = crate::services::herdr_launch::host_kind_temp_ext_for_test();
        for (extension, value) in [(host_kind, "herdr"), ("spawn_nonce", nonce.as_str())] {
            let path = crate::services::session_host::session_temp_path(session, extension);
            fs::write(path, value).unwrap();
        }
        let key = crate::services::discord::adk_session::build_namespaced_session_key(
            token, provider, session,
        );
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution)
            VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, $5)",
        )
        .bind(key)
        .bind(provider.as_str())
        .bind(token)
        .bind(channel.to_string())
        .bind(serde_json::to_value(record).unwrap())
        .execute(pool)
        .await
        .unwrap();
        let registry = peer.registry_on_this_thread();
        let admission = force_for_test(Admission::new(
            true,
            Some(root.join("fixture-admission-off")),
        ));
        Self {
            _registry: registry,
            _admission: admission,
            peer,
            nonce,
        }
    }

    pub(crate) fn nonce(&self) -> &str {
        &self.nonce
    }

    pub(crate) fn screen(&self, text: &str) {
        use crate::services::session_host::herdr_socket_rig_tests::PANE;
        self.peer.answer("pane.read", serde_json::json!({"type": "pane_read", "read": {
            "pane_id": PANE, "workspace_id": "w1", "tab_id": "w1:1", "source": "recent_unwrapped",
            "format": "text", "text": text, "revision": 3, "truncated": false
        }}));
    }

    pub(crate) fn on_send(&self, f: impl FnMut(&serde_json::Value) + Send + 'static) {
        self.peer.on_send(f);
    }

    pub(crate) fn unanswered(&self, failed: bool) {
        self.peer.leave_sends_unanswered(failed);
    }

    pub(crate) fn unanswered_after(&self, answered: usize) {
        self.peer.answer_sends_then_leave_unanswered(answered);
    }

    pub(crate) fn calls(&self) -> usize {
        self.peer.sends().len()
    }

    pub(crate) fn reads(&self) -> usize {
        let requests = self.peer.requests().into_iter();
        requests.filter(|r| r["method"] == "pane.read").count()
    }

    pub(crate) fn configure(
        &self,
        channel: u64,
    ) -> crate::config::session_hosts::ForcedSessionHosts {
        use crate::services::session_host::herdr_socket_rig_tests::{KEY, NODE, SESSION};
        let config = serde_json::from_value(serde_json::json!({
            "server": {}, "cluster": {"instance_id": NODE},
            "agents": [{"id": "inject", "name": "Inject", "channels": {
                "claude": {"id": channel.to_string(), "runtime": "tui"}}}],
            "session_hosts": {"herdr": {
                "endpoints": {(KEY): {"mode": "user_default", "execution_node": NODE, "socket_path": self.peer.socket(),
                    "herdr_home": "/adk/herdr", "herdr_session": SESSION}},
                "channels": {(channel.to_string()): KEY}}}
        }))
        .unwrap();
        crate::config::session_hosts::force_config_for_test(&config)
    }
}

pub(crate) struct HerdrReadyChannel {
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _switch: crate::services::turn_host::ForcedSwitch,
    _codex: Option<crate::services::turn_host::ForcedCodexSwitch>,
    _admission: crate::services::herdr_admission::ForcedAdmission,
    _owned: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    _writer: crate::services::herdr_launch::WriterAcceptsGuard,
    _intake: crate::services::tui_o::cutover::intake_route::test_probe::ProbeGuard,
}

impl HerdrReadyChannel {
    pub(crate) fn claude(channel: u64) -> Self {
        Self::new(channel, RuntimeHandoffKind::ClaudeTui)
    }

    pub(crate) fn codex(channel: u64) -> Self {
        Self::new(channel, RuntimeHandoffKind::CodexTui)
    }

    fn new(channel: u64, kind: RuntimeHandoffKind) -> Self {
        use crate::services::herdr_admission::{Admission, force_for_test};
        use crate::services::session_host::herdr_socket_rig_tests::NODE;
        let root = crate::config::runtime_root().expect("isolated fixture root");
        let (store, era) = crate::services::herdr_launch::o_store_for_test(&root, &[channel]);
        let mut seeded = match store.open_channel(&era, channel).unwrap() {
            Some(seeded) => seeded,
            None => {
                store
                    .init_fixture_channel(&crate::services::tui_o::store::Initialized {
                        initial_binding_seq: None,
                        policy_parent: None,
                        channel,
                        sources: Vec::new(),
                        initial_anchor: 1,
                        build_digest: "test".into(),
                        at: chrono::Utc::now(),
                    })
                    .unwrap();
                store.open_channel(&era, channel).unwrap().unwrap()
            }
        };
        seeded.set_binding_checkpoint(1).unwrap();
        let stop = root.join("fixture-admission-off");
        Self {
            _hosts: crate::config::session_hosts::force_for_test(Some(NODE), &[(channel, NODE)]),
            _switch: crate::services::turn_host::force_switch_for_test(Some(true)),
            _codex: (kind == RuntimeHandoffKind::CodexTui)
                .then(|| crate::services::turn_host::force_codex_switch_for_test(Some(true))),
            _admission: force_for_test(Admission::new(true, Some(stop))),
            _owned: crate::services::tui_o::cutover::test_override::force_channels(&[(
                channel, kind,
            )]),
            _writer: crate::services::herdr_launch::force_writer_accepts(Some(true)),
            _intake: crate::services::tui_o::cutover::intake_route::test_probe::answer_with(
                move |id| id == channel,
            ),
        }
    }
}

pub(crate) struct InjectPane {
    dir: tempfile::TempDir,
    channel: u64,
    hosted: Option<HostedPaneRig>,
}

impl InjectPane {
    /// The pane's Claude session, which names its transcript file as Claude does.
    pub(crate) const SESSION: &str = "0b5ac7e2-6d1f-4a3e-9c84-2f7d1e6a9b30";
    pub(crate) const TRANSCRIPT: &str = "0b5ac7e2-6d1f-4a3e-9c84-2f7d1e6a9b30.jsonl";

    pub(crate) fn new(channel: u64, mode: &str) -> Self {
        let root = Path::new(crate::runtime_layout::REPO_ROOT).join("target/busy-inject-tmp");
        fs::create_dir_all(&root).unwrap();
        let pane = Self {
            dir: tempfile::tempdir_in(root).unwrap(),
            channel,
            hosted: None,
        };
        pane.set(Self::TRANSCRIPT, BUSY_TURN);
        pane.set("attach", "0");
        pane.set(
            "cap.before",
            &format!("⏺ Working on it.\n\n{SPINNER}\n\n{BORDER}\n❯\u{00a0}\n{BORDER}\n{FOOTER}"),
        );
        let program = pane.path("tmux");
        pane.set(
            "tmux",
            &RETIRED_EXECUTOR.replace("@D@", &pane.dir.path().display().to_string()),
        );
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let session = pane.session();
        let binding = crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: pane.path(Self::TRANSCRIPT).display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        };
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(&session, binding);
        test_hook::set(channel, InjectMode::parse(Some(mode)), program);
        pane
    }

    pub(crate) async fn hosted(channel: u64, mode: &str, pool: &sqlx::PgPool, token: &str) -> Self {
        let mut pane = Self::new(channel, mode);
        pane.bind_hosted(pool, token).await;
        pane
    }

    pub(crate) fn release_host(&mut self) {
        self.hosted = None;
    }

    pub(crate) fn lose_paste_answer(&self) {
        self.hosted.as_ref().expect("hosted pane").unanswered(true);
    }

    pub(crate) async fn bind_hosted(&mut self, pool: &sqlx::PgPool, token: &str) {
        let host = HostedPaneRig::bind(
            pool,
            token,
            &ProviderKind::Claude,
            self.channel,
            &self.session(),
        )
        .await;
        host.screen(&self.read("cap.before").unwrap());
        let dir = self.dir.path().to_path_buf();
        let mut pasted = String::new();
        host.on_send(move |params| {
            use std::io::Write;
            let append = |path: &Path, value: &str| {
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .unwrap();
                writeln!(file, "{value}").unwrap();
            };
            if dir.join("fail_paste").exists() {
                return;
            }
            if let Some(text) = params["text"].as_str() {
                pasted = text
                    .strip_prefix("\u{1b}[200~")
                    .and_then(|text| text.strip_suffix("\u{1b}[201~"))
                    .unwrap_or(text)
                    .to_string();
                fs::write(dir.join("buffer"), &pasted).unwrap();
                let nonce = pasted
                    .lines()
                    .next()
                    .and_then(|head| head.split_once("[User: "))
                    .and_then(|(_, head)| head.split_once(']'))
                    .map(|(head, _)| crate::services::tui_input::human_frame::untagged(head).1);
                if let Some(nonce) = nonce {
                    fs::write(dir.join("nonce"), nonce).unwrap();
                }
                fs::write(dir.join("pasted"), "").unwrap();
                append(&dir.join("keys"), "paste-buffer");
            } else if params["keys"] == serde_json::json!(["enter"]) {
                append(&dir.join("keys"), "send-keys");
                let escaped = |s: &str| {
                    let json = serde_json::to_string(s).unwrap();
                    json[1..json.len() - 1].to_string()
                };
                let row = fs::read_to_string(dir.join("receipt"))
                    .map(|row| {
                        row.trim().replace("@BODY@", &escaped(&pasted)).replace(
                            "@HEAD@",
                            &escaped(pasted.lines().next().unwrap_or_default()),
                        )
                    })
                    .unwrap_or_else(|_| {
                        let composer = dir.join("composer");
                        let mut content = fs::read_to_string(&composer).unwrap_or_default();
                        content.push_str(&pasted);
                        fs::write(composer, "").unwrap();
                        serde_json::json!({
                            "type": "queue-operation", "operation": "enqueue",
                            "content": content, "sessionId": Self::SESSION,
                            "timestamp": "2026-10-06T00:00:00.000Z"
                        })
                        .to_string()
                    });
                if !row.is_empty() {
                    append(&dir.join(Self::TRANSCRIPT), &row);
                }
            }
        });
        self.hosted = Some(host);
    }

    pub(crate) fn clear_paste_failure(&self) {
        fs::remove_file(self.path("fail_paste")).unwrap();
        if let Some(host) = &self.hosted {
            host.unanswered(false);
        }
    }

    pub(crate) fn hosted_execution_nonce(&self) -> &str {
        self.hosted.as_ref().expect("hosted test execution").nonce()
    }

    pub(crate) fn host_calls(&self) -> usize {
        self.hosted.as_ref().map_or(0, HostedPaneRig::calls)
    }

    pub(crate) fn host_reads(&self) -> usize {
        self.hosted.as_ref().map_or(0, HostedPaneRig::reads)
    }

    pub(crate) fn configure_host(&self) -> crate::config::session_hosts::ForcedSessionHosts {
        let host = self.hosted.as_ref().expect("hosted pane");
        host.configure(self.channel)
    }

    pub(crate) fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.path(name)).ok()
    }

    pub(crate) fn records(&self) -> Vec<String> {
        self.lines(Self::TRANSCRIPT)
            .into_iter()
            .skip(2)
            .map(|line| {
                let record: serde_json::Value = serde_json::from_str(&line).unwrap();
                record["content"].as_str().unwrap().to_string()
            })
            .collect()
    }

    /// The tmux name the channel name `inject-<channel>` resolves to.
    pub(crate) fn session(&self) -> String {
        ProviderKind::Claude.build_tmux_session_name(&format!("inject-{}", self.channel))
    }

    /// The hidden attempt id from the tmux buffer name; it is absent from visible input.
    pub(crate) fn nonce(&self) -> Option<String> {
        self.read("nonce").map(|id| id.trim().to_string())
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub(crate) fn set(&self, name: &str, value: &str) {
        fs::write(self.path(name), value).unwrap();
        if let Some(host) = &self.hosted {
            match name {
                "cap.before" => host.screen(value),
                "fail_paste" => host.unanswered(true),
                _ => {}
            }
        }
    }

    fn lines(&self, name: &str) -> Vec<String> {
        let text = fs::read_to_string(self.path(name)).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    pub(crate) fn tmux_calls(&self) -> usize {
        self.lines("log").len()
    }

    /// Paste and Enter commands the server applied.
    pub(crate) fn keys(&self) -> Vec<String> {
        let first_word = |line: String| line.split_whitespace().next().unwrap_or("").to_string();
        self.lines("keys").into_iter().map(first_word).collect()
    }

    /// Whether a decoded submission contains exactly the complete pasted buffer.
    pub(crate) fn transcript_recorded_the_paste(&self) -> bool {
        let Some(buffer) = self.read("buffer").filter(|text| !text.is_empty()) else {
            return false;
        };
        self.records().iter().any(|record| record == &buffer)
    }
}

impl Drop for InjectPane {
    fn drop(&mut self) {
        test_hook::clear(self.channel);
    }
}

/// A Claude bot on `channels`, owner 100 and allowed author 200, with `pool` for the host guard.
pub(crate) async fn register_inject_runtime(
    registry: &HealthRegistry,
    channels: &[u64],
    pool: Option<sqlx::PgPool>,
) -> Arc<SharedData> {
    register_inject_runtime_for_provider(registry, channels, pool, ProviderKind::Claude).await
}

pub(crate) async fn register_inject_runtime_for_provider(
    registry: &HealthRegistry,
    channels: &[u64],
    pool: Option<sqlx::PgPool>,
    provider: ProviderKind,
) -> Arc<SharedData> {
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    {
        let mut settings = shared.settings.write().await;
        settings.provider = provider.clone();
        settings.owner_user_id = Some(100);
        settings.allowed_user_ids = vec![200];
        settings.allowed_channel_ids = channels.to_vec();
    }
    registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    shared
}

/// A fake Discord API for this thread while it lives: every channel is in server 1, whose members
/// are all nicknamed `nick`, and every Discord message is `writer`'s.
pub(crate) struct NameRest {
    _rest: crate::services::discord::shared_state::test_rest::Guard,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for NameRest {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub(crate) async fn name_rest(nick: &'static str, writer: u64) -> NameRest {
    use axum::response::IntoResponse;
    use serde_json::json;
    let user = |id: &str| json!({"id": id, "username": "username", "discriminator": "0"});
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| async move {
        let path = uri.path();
        if let Some(id) = path.strip_prefix("/api/v10/guilds/1/members/") {
            let member = json!({"user": user(id), "nick": nick, "roles": [], "deaf": false,
                "mute": false, "flags": 0});
            return axum::Json(member).into_response();
        }
        let rest = path.strip_prefix("/api/v10/channels/").unwrap_or_default();
        if let Some((channel, id)) = rest.split_once("/messages/") {
            let message = json!({"id": id, "channel_id": channel, "author": user(&writer.to_string()),
                "content": "", "timestamp": "2026-07-26T00:00:00.000000+00:00",
                "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
                "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0});
            return axum::Json(message).into_response();
        }
        let channel = json!({"id": rest, "type": 0, "name": "inject", "guild_id": "1",
            "position": 0, "permission_overwrites": [], "nsfw": false, "parent_id": null});
        axum::Json(channel).into_response()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = poise::serenity_prelude::HttpBuilder::new("inject-test-token")
        .proxy(proxy)
        .ratelimiter_disabled(true)
        .build();
    let rest = crate::services::discord::shared_state::test_rest::install(Arc::new(http));
    NameRest {
        _rest: rest,
        server,
    }
}

/// Ends the turn holding the channel's mailbox slot.
pub(crate) async fn end_turn(shared: &SharedData, channel: u64) {
    shared
        .mailboxes
        .handle(ChannelId::new(channel))
        .hard_stop()
        .await;
}

pub(crate) async fn queue_texts(shared: &SharedData, channel: u64) -> Vec<String> {
    let snapshot =
        crate::services::discord::mailbox_snapshot(shared, ChannelId::new(channel)).await;
    let queue = snapshot.intervention_queue.iter();
    queue.map(|item| item.text.clone()).collect()
}

/// A claim of `kind` on message `channel + 10`, as intake, a TUI-direct relay or a monitor takes it.
pub(crate) async fn claim_kinded(
    shared: &SharedData,
    channel: u64,
    kind: ActiveTurnKind,
) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    let (user, message) = (UserId::new(7), MessageId::new(channel + 10));
    let start = crate::services::discord::mailbox_try_start_turn_kinded;
    let channel = ChannelId::new(channel);
    assert!(start(shared, channel, token.clone(), user, message, kind).await);
    token
}

pub(crate) struct BusyChannel {
    _gateway: crate::services::discord::health::test_support::ReadyGatewayForTests,
    _active: Arc<CancelToken>,
}

pub(crate) async fn hold_busy_channel(shared: &SharedData, channel: u64) -> BusyChannel {
    use crate::services::discord::health::test_support::gateway_ready_for_tests;
    let gateway = gateway_ready_for_tests(shared, &[channel]).await;
    start_without_gateway(channel);
    BusyChannel {
        _gateway: gateway,
        _active: claim_kinded(shared, channel, ActiveTurnKind::UserOrAgent).await,
    }
}

#[test]
fn the_switch_opens_only_on_external_or_all() {
    assert_eq!(inject::INJECT_ENV, "ADK_BUSY_INJECT");
    #[rustfmt::skip]
    let cases = [(None, InjectMode::Off), (Some(""), InjectMode::Off), (Some("on"), InjectMode::Off),
        (Some("External"), InjectMode::Off), (Some("external"), InjectMode::External),
        (Some(" all\n"), InjectMode::All), (Some("off"), InjectMode::Off)];
    for (value, mode) in cases {
        assert_eq!(InjectMode::parse(value), mode, "{value:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_of_another_runtime_stops_before_the_transition_and_the_pane_pg() {
    use crate::services::tui_prompt_dedupe::{
        register_tmux_runtime_binding, runtime_binding_for_tmux_session,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ch = 6_245_802;
    let shared = register_inject_runtime(&HealthRegistry::new(), &[ch], Some(pool.clone())).await;
    let pane = InjectPane::hosted(ch, "all", &pool, &shared.token_hash).await;
    let request = HumanInputRequest {
        channel_id: ChannelId::new(ch),
        provider: ProviderKind::Claude,
        text: "status?".to_string(),
        author_id: 200,
        source: "imessage".to_string(),
        metadata: None,
        channel_name_hint: None,
    };
    assert!(inject::external_ready(&shared, &request).await);
    let mut binding = runtime_binding_for_tmux_session(&pane.session()).expect("pane binding");
    binding.runtime_kind = RuntimeHandoffKind::CodexTui;
    register_tmux_runtime_binding(&pane.session(), binding);
    let transition = shared.session_transition_locks.lock(ChannelId::new(ch));
    let _held = transition.try_lock_owned().expect("transition free");
    let outcome = inject::attempt(&shared, &request, inject::Origin::External).await;
    let refused = inject::InjectAttempt::NotSent("session_unresolved");
    assert_eq!((outcome, pane.host_calls()), (refused, 0));
}

impl InjectPane {
    /// A menu above the composer, so the paste is vetoed as `modal` before any key. It replaces
    /// any screen an earlier paste drew.
    pub(crate) fn menu(&self) {
        let menu = "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEnter to select · Esc to cancel";
        let pane = format!("{menu}\n{BORDER}\n❯\u{00a0}\n{BORDER}\n{FOOTER}");
        self.set("cap.before", &pane);
        let _ = fs::remove_file(self.path("pasted"));
    }

    /// A pane whose turn has ended; with an ended transcript the paste is vetoed as `not_busy`.
    pub(crate) fn idle(&self) {
        let pane = format!("⏺ Done.\n\n{BORDER}\n❯\u{00a0}\n{BORDER}\n{FOOTER}");
        self.set("cap.before", &pane);
    }
}
