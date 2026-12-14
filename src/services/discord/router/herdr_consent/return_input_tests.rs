//! Owner return and retry paths through the real consent store, approval store and mailbox.
use super::*;
use crate::config::session_hosts::{
    BootSessionHosts, ForcedSessionHosts,
    approval_store::{ApprovalStore as _, FileApprovalStore},
    migration,
};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{IdleQueueKickoffChannelOutcome, queue_io};
use crate::services::turn_orchestrator::{Intervention, InterventionMode, QueuePersistenceContext};
use serde_json::json;
use std::sync::Mutex;

const CHANNEL: u64 = discord_mock::CHANNEL_ID;
const BOT: u64 = 940_487_400_000_003;
const SOCKET: &str = "/adk/herdr/agentdesk.sock";
type Calls = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

#[derive(Clone)]
struct Http(Calls);
async fn http(
    axum::extract::State(Http(calls)): axum::extract::State<Http>,
    request: axum::http::Request<axum::body::Body>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let (path, method) = (request.uri().path().to_owned(), request.method().clone());
    let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    calls.lock().unwrap().push((path.clone(), body.clone()));
    if path.ends_with("/callback") {
        return axum::http::StatusCode::NO_CONTENT.into_response();
    }
    if method == axum::http::Method::GET && path.ends_with("/users/@me") {
        let mut user = serde_json::to_value(discord_mock::user_message(1, "bot").author).unwrap();
        (user["id"], user["bot"]) = (json!(BOT.to_string()), json!(true));
        return axum::Json(user).into_response();
    }
    if method == axum::http::Method::GET && path.ends_with(&format!("/channels/{CHANNEL}")) {
        return axum::Json(json!({"id":CHANNEL.to_string(),"type":0,"guild_id":"96326000999","name":"return-consent-cc","position":0,"permission_overwrites":[],"nsfw":false,"parent_id":null})).into_response();
    }
    let mut response =
        serde_json::to_value(discord_mock::user_message(940_487_400_000_051, "reply")).unwrap();
    response["content"] = body.get("content").cloned().unwrap_or_default();
    if let Some(components) = body.get("components") {
        response["components"] = components.clone();
    }
    axum::Json(response).into_response()
}

struct Fixture {
    runtime: tempfile::TempDir,
    workspace: tempfile::TempDir,
    _env: (
        crate::config::TestEnvVarGuard,
        crate::config::TestEnvVarGuard,
    ),
    ctx: serenity::Context,
    data: Data,
    calls: Calls,
    servers: [tokio::task::JoinHandle<()>; 2],
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.servers.iter().for_each(tokio::task::JoinHandle::abort);
    }
}

impl Fixture {
    async fn new() -> Self {
        let runtime = tempfile::tempdir().unwrap();
        let root = crate::config::set_agentdesk_root_for_test(runtime.path());
        let workspace = tempfile::tempdir().unwrap();
        let path = crate::runtime_layout::config_file_path(runtime.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &path,
        );
        let (_, gateway, gateway_server) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let calls = Calls::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .fallback(http)
            .with_state(Http(calls.clone()));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        let data = restarted().await;
        let fixture = Self {
            runtime,
            workspace,
            _env: (root, config),
            ctx,
            data,
            calls,
            servers: [server, gateway_server],
        };
        fixture.legacy(SOCKET);
        fixture
    }

    /// Writes a legacy default endpoint and returns the resolved boot candidate.
    fn legacy(&self, socket: &str) -> BootSessionHosts {
        let path = crate::runtime_layout::config_file_path(self.runtime.path());
        let config = json!({"server":{},"cluster":{"instance_id":"node"},
            "agents":[{"id":"return-consent","name":"Return fixture","provider":"claude",
                "channels":{"claude":{"id":CHANNEL.to_string(),"name":"return-consent-cc","workspace":self.workspace.path(),"runtime":"tui"}}}],
            "session_hosts":{"herdr":{"endpoints":{"node-endpoint":{"execution_node":"node","socket_path":socket,
                "herdr_home":"/adk/herdr","herdr_session":"agentdesk"}},"default_endpoint":"node-endpoint"}}});
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        BootSessionHosts::from_config(&crate::config::load().unwrap()).unwrap()
    }

    async fn command(&self, id: u64, text: &str) -> String {
        self.command_as(&self.data, id, text).await
    }

    /// Sends `text` through the real text-command dispatch and returns the reply.
    async fn command_as(&self, data: &Data, id: u64, text: &str) -> String {
        let message = discord_mock::user_message(id, text);
        let before = self.calls.lock().unwrap().len();
        let handled = crate::services::discord::commands::handle_text_command(
            &self.ctx,
            &message,
            data,
            message.channel_id,
            text,
        )
        .await;
        assert!(matches!(handled, Ok(true)), "{text}: {handled:?}");
        let calls = self.calls.lock().unwrap();
        let replies = calls[before..]
            .iter()
            .filter(|(path, body)| path.ends_with("/messages") && body.get("components").is_none());
        replies
            .filter_map(|(_, body)| body["content"].as_str())
            .collect()
    }

    async fn enqueue(&self, source: u64, generation: u64) {
        let item = Intervention {
            author_id: discord_mock::user_message(1, "").author.id,
            author_is_bot: false,
            message_id: serenity::MessageId::new(source),
            queued_generation: generation,
            source_message_ids: vec![serenity::MessageId::new(source)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: format!("payload {source}"),
            mode: InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: Some(format!("reply {source}")),
            has_reply_boundary: true,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        };
        let enqueued = self.mailbox().enqueue(item, self.persistence()).await;
        assert!(enqueued.enqueued && enqueued.persistence_error.is_none());
    }

    fn mailbox(&self) -> crate::services::turn_orchestrator::ChannelMailboxHandle {
        self.data.shared.mailbox(serenity::ChannelId::new(CHANNEL))
    }

    fn persistence(&self) -> QueuePersistenceContext {
        QueuePersistenceContext::new(&ProviderKind::Claude, &self.data.shared.token_hash, None)
    }

    async fn queued(&self) -> Vec<u64> {
        let queue = self.mailbox().snapshot().await.intervention_queue;
        queue.iter().map(|item| item.message_id.get()).collect()
    }
}

/// Runtime state as a fresh process has it before any queue restore.
async fn restarted() -> Data {
    let shared = crate::services::discord::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(discord_mock::user_message(1, "").author.id.get());
        settings.allowed_channel_ids = vec![CHANNEL];
    }
    Data {
        shared,
        token: "test-token".into(),
        provider: ProviderKind::Claude,
    }
}

/// Takes the head as a finished turn would; records each payload it ran.
async fn drain(shared: &Arc<SharedData>, ran: &Mutex<Vec<String>>) -> bool {
    let channel = serenity::ChannelId::new(CHANNEL);
    let context = QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
    let taken = shared.mailbox(channel).take_next_soft(context).await;
    let Some(item) = taken.intervention else {
        return false;
    };
    ran.lock().unwrap().push(item.text.clone());
    let lease = taken.dispatch_lease.expect("dequeue lease");
    crate::services::discord::mailbox_abandon_unclaimed_dispatch_after_success(
        shared,
        &ProviderKind::Claude,
        channel,
        item.message_id,
        lease,
    )
    .await;
    true
}

fn key(config: &std::path::Path, target: &std::path::Path) -> consent::ConsentKey {
    consent::ConsentKey {
        node: "node".into(),
        // SAFETY: geteuid has no preconditions and cannot fail.
        user: unsafe { libc::geteuid() },
        socket: SOCKET.into(),
        named_session: "agentdesk".into(),
        config: config.into(),
        target: target.into(),
    }
}

fn question(key: &consent::ConsentKey, preview: &Preview, source: u64, fifo: u64) -> Question {
    Question {
        key: key.clone(),
        preview: preview.clone(),
        owner: discord_mock::user_message(1, "").author.id.get(),
        bot: BOT,
        provider: "claude".into(),
        channel: CHANNEL,
        message: 0,
        intent: consent::IntentRef {
            store: "mailbox".into(),
            id: format!("{source}:{fifo}"),
            provider: "claude".into(),
            channel: CHANNEL,
            source_message: source,
            fifo,
        },
    }
}

use consent::{Preview, Question, settlement::Resolution};

fn preview() -> Preview {
    let mut witness = crate::services::session_host::ServerWitness::for_test(7);
    witness.socket = SOCKET.into();
    Preview {
        revision: 1,
        witness,
        target_hash: [1; 32],
        chain_hash: [2; 32],
        checker_hash: [3; 32],
    }
}

fn user_default() -> BootSessionHosts {
    let forced = session_hosts::force_for_test(Some("node"), &[(CHANNEL, "node")])
        .with_mode(EndpointMode::UserDefault);
    let hosts = session_hosts::with_boot(|boot| boot.unwrap().clone());
    drop(forced);
    hosts
}

struct NoRowReads;
impl migration::RowSource for NoRowReads {
    async fn rows(
        &self,
        _: &std::collections::BTreeSet<u64>,
    ) -> Result<Vec<migration::MigrationRow>, String> {
        panic!("a retired candidate must be rejected before reading rows")
    }
}

async fn boot(approvals: &FileApprovalStore, candidate: &BootSessionHosts) -> ForcedSessionHosts {
    let selected = migration::select(
        candidate.clone(),
        approvals,
        &NoRowReads,
        &migration::ConsentHolds,
        false,
    )
    .await;
    selected.check_installable().unwrap();
    session_hosts::force_selected_for_test(selected)
}

/// Holds `source` in the channel's consent as admission does, creating it denied when absent.
fn hold_denied(source: u64, generation: u64) -> Consent {
    let key = key(
        "/adk/return-fixture/config.toml".as_ref(),
        "/adk/return-fixture/config.toml".as_ref(),
    );
    let held = store()
        .hold(
            Question {
                message: 100,
                ..question(&key, &preview(), source, generation)
            },
            now(),
        )
        .unwrap()
        .into_consent();
    match held.state {
        State::Pending => store()
            .decide_for_test(&held, held.owner, false, now())
            .unwrap(),
        _ => held,
    }
}

fn kicks_drain(ran: &Arc<Mutex<Vec<String>>>) -> queue_io::IdleQueueKickHookResetForTests {
    let ran = ran.clone();
    queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(move |shared, _, _, _| {
        let ran = ran.clone();
        Box::pin(async move {
            let started = drain(&shared, &ran).await;
            Some(IdleQueueKickoffChannelOutcome { started })
        })
    }))
}

#[tokio::test(flavor = "current_thread")]
async fn retired_rollbacks_leave_originals_queued_in_fifo() {
    let f = Fixture::new().await;
    let ran = Arc::new(Mutex::new(Vec::new()));
    let _kicks = kicks_drain(&ran);
    let approvals = FileApprovalStore(Some(f.runtime.path().join("approvals")));
    let user = user_default();
    approvals.save(&user).unwrap();
    let (a, b) = (940_487_400_000_301, 940_487_400_000_302);
    f.enqueue(a, 17).await;
    f.enqueue(b, 18).await;
    hold_denied(a, 17);
    hold_denied(b, 18);
    let before = store().load_all().unwrap();

    for (id, socket) in [(1, SOCKET), (2, "/adk/herdr/legacy-two.sock"), (3, SOCKET)] {
        let target = f.legacy(socket);
        let _boot = boot(&approvals, &target).await;
        assert_eq!(
            session_hosts::with_boot_migration(|meta| {
                meta.and_then(|meta| meta.migration()).map(|d| d.reason)
            }),
            Some("legacy_dedicated_retired"),
        );
        assert_eq!(
            session_hosts::with_boot(|boot| boot.cloned()),
            Some(user.clone())
        );
        let reply = f.command(id, "!herdr consent return").await;
        assert!(reply.contains("거부되지 않았습니다"), "{reply}");
        startup::restore(&f.ctx.http, &f.data.shared, &ProviderKind::Claude)
            .await
            .unwrap();
        assert_eq!(store().load_all().unwrap(), before);
        assert_eq!(f.queued().await, vec![a, b]);
        assert!(ran.lock().unwrap().is_empty());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn return_refuses_and_writes_nothing_until_every_precondition_holds() {
    let f = Fixture::new().await;
    let approvals = FileApprovalStore(Some(f.runtime.path().join("approvals")));
    let user = user_default();
    approvals.save(&user).unwrap();
    let a = 940_487_400_000_311;
    f.enqueue(a, 17).await;
    hold_denied(a, 17);
    let unchanged = store().load_all().unwrap();
    let remote = session_hosts::force_for_test(Some("gateway"), &[(CHANNEL, "node")])
        .with_mode(EndpointMode::UserDefault);
    let reads = STORE_READS.load(std::sync::atomic::Ordering::SeqCst);
    let reply = f.command(1, "!herdr consent return").await;
    assert!(
        reply.contains("실행 노드 node의 gateway에서 !herdr consent return"),
        "{reply}"
    );
    assert_eq!(STORE_READS.load(std::sync::atomic::Ordering::SeqCst), reads);
    drop(remote);

    let first = f.legacy(SOCKET);
    let _boot = boot(&approvals, &first).await;
    f.legacy("/adk/herdr/edited.sock");
    let reply = f.command(2, "!herdr consent return").await;
    assert!(reply.contains("설정이 바뀌었습니다"), "{reply}");
    assert_eq!(store().load_all().unwrap(), unchanged);
    assert_eq!(f.queued().await, vec![a]);
}

// Boot replay of an Applied receipt releases only unreturned input.
#[tokio::test(flavor = "current_thread")]
async fn applied_boot_replay_never_runs_a_returned_input() {
    let f = Fixture::new().await;
    let ran = Arc::new(Mutex::new(Vec::new()));
    let _kicks = kicks_drain(&ran);
    let _boot = session_hosts::force_for_test(Some("node"), &[(CHANNEL, "node")])
        .with_mode(EndpointMode::UserDefault);
    let _peer = Peer::set(Arc::new(Broken));
    let (kept, returned) = (940_487_400_000_321, 940_487_400_000_322);
    f.enqueue(kept, 17).await;
    f.enqueue(returned, 18).await;
    let key = key(
        "/adk/return-fixture/config.toml".as_ref(),
        "/adk/return-fixture/config.toml".as_ref(),
    );
    store()
        .hold(
            Question {
                message: 100,
                ..question(&key, &preview(), kept, 17)
            },
            now(),
        )
        .unwrap();
    let held = store()
        .hold(
            Question {
                message: 100,
                ..question(&key, &preview(), returned, 18)
            },
            now(),
        )
        .unwrap()
        .into_consent();
    let intent = held.intents[1].clone();
    let held = store()
        .settle(&held, &[(intent, Resolution::Returned { target: [7; 32] })])
        .unwrap();
    applied(&held);
    for _ in 0..2 {
        startup::restore(&f.ctx.http, &f.data.shared, &ProviderKind::Claude)
            .await
            .unwrap();
    }
    assert_eq!(*ran.lock().unwrap(), vec![format!("payload {kept}")]);
    assert_eq!(f.queued().await, vec![returned]);
}

fn applied(held: &Consent) -> Consent {
    let accepted = store()
        .decide_for_test(held, held.owner, true, now())
        .unwrap();
    let receipt = consent::ApplyResult {
        before: Some([1; 32]),
        after: Some([4; 32]),
        backup: None,
        detail: None,
    };
    store().record_apply_for_test(&accepted, receipt).unwrap()
}

struct Broken;
impl PeerSource for Broken {
    fn snapshot(
        &self,
    ) -> Result<
        crate::services::session_host::policy::peer::PeerSnapshot,
        crate::services::session_host::policy::Unverified,
    > {
        Err(crate::services::session_host::policy::Unverified::Identity)
    }
}

struct Peer(Option<Arc<dyn PeerSource>>);
impl Peer {
    fn set(source: Arc<dyn PeerSource>) -> Self {
        Self(TEST_SOURCE.with(|current| current.replace(Some(source))))
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        TEST_SOURCE.with(|current| *current.borrow_mut() = self.0.take());
    }
}
