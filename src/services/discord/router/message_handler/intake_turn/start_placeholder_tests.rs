//! Refused starts through the real intake and kickoff entries leave none of their own placeholders;
//! the admitted start ends in one answer.

use super::super::super::provider_dispatch::{COUNTED_DISPATCHES, INPUT_PROMPT_PROBE};
use super::*;
use crate::services::discord::admin_host_guard::tests::api_child;
use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
use crate::services::discord::{inflight, queue_dispatch};
use axum::http::Method;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const FIRST_POSTED: u64 = 950_001;
const ANSWER: &str = "pong from the admitted turn";
const TS: &str = "2026-10-28T00:00:00+00:00";

/// A Discord stand-in whose message POSTs get distinct ids.
struct Discord {
    mock: MockDiscord,
    channel: ChannelId,
    minted: Arc<Mutex<Vec<u64>>>,
    seeded: BTreeMap<u64, String>,
}

impl Discord {
    async fn start(channel: ChannelId, seeded: BTreeMap<u64, String>) -> Self {
        let minted: Arc<Mutex<Vec<u64>>> = Arc::default();
        let mint = minted.clone();
        let next = AtomicU64::new(FIRST_POSTED);
        let messages = format!("/api/v10/channels/{channel}/messages");
        let mock = MockDiscord::start_with(Arc::new(move |method: &Method, path: &str| {
            if *method == Method::GET && path == format!("/api/v10/channels/{channel}") {
                let guild = crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock::guild_channel_json;
                return Some((200, guild(channel.get(), "start-placeholder-claude")));
            }
            if *method == Method::POST && path == messages {
                let id = next.fetch_add(1, Ordering::SeqCst);
                mint.lock().unwrap().push(id);
                return Some((200, message_json(id, channel.get(), 1, "", TS)));
            }
            let id: u64 = path
                .strip_prefix(messages.as_str())?
                .strip_prefix('/')?
                .parse()
                .ok()?;
            match *method {
                Method::PATCH => Some((200, message_json(id, channel.get(), 1, "", TS))),
                _ => None,
            }
        }))
        .await;
        Self {
            mock,
            channel,
            minted,
            seeded,
        }
    }

    fn messages_path(&self) -> String {
        format!("/api/v10/channels/{}/messages", self.channel)
    }

    /// The channel as shown now: seeded messages, then every successful POST, PATCH and DELETE.
    fn messages(&self) -> BTreeMap<u64, String> {
        let mut shown = self.seeded.clone();
        let mut minted = self.minted.lock().unwrap().clone().into_iter();
        let prefix = self.messages_path();
        for request in self.mock.successful_requests_for(self.channel.get()) {
            let (method, rest) = request.split_once(' ').unwrap();
            let (path, body) = rest.split_once(' ').unwrap_or((rest, ""));
            let content = serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|body| body["content"].as_str().map(str::to_owned));
            if method == "POST" && path == prefix {
                shown.insert(minted.next().unwrap(), content.unwrap_or_default());
                continue;
            }
            let Some(id) = path
                .strip_prefix(prefix.as_str())
                .and_then(|id| id.strip_prefix('/')?.parse::<u64>().ok())
            else {
                continue;
            };
            match method {
                "PATCH" => {
                    if let (Some(text), Some(slot)) = (content, shown.get_mut(&id)) {
                        *slot = text;
                    }
                }
                "DELETE" => {
                    shown.remove(&id);
                }
                _ => {}
            }
        }
        shown
    }

    /// Shown messages still carrying the processing spinner.
    fn placeholders(&self) -> Vec<u64> {
        let shown = self.messages();
        shown
            .into_iter()
            .filter(|(_, text)| text.contains('⠋'))
            .map(|(id, _)| id)
            .collect()
    }
}

struct Host {
    discord: Discord,
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    blocker_anchor: u64,
    _workspace: tempfile::TempDir,
    _routing: crate::config::TestEnvVarGuard,
    _ready: crate::config::TestEnvVarGuard,
    _config: crate::config::TestEnvVarGuard,
    _root: crate::config::TestRuntimeRootGuard,
}

/// A Claude pipe channel whose durable row, anchored on its own message, belongs to another turn.
async fn blocked_host(channel: u64) -> Host {
    let root = crate::config::TestRuntimeRootGuard::new();
    let runtime_root = crate::services::discord::runtime_store::agentdesk_root().unwrap();
    let config_path = crate::runtime_layout::config_file_path(&runtime_root);
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(
        &config_path,
        "server: {}\ndata: {dir: data}\nagents: []\nproviders: {claude: {tui_hosting: false}}\n",
    )
    .unwrap();
    let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &config_path,
    );
    let routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        "disabled".as_ref(),
    );
    // No tmux host backs this fixture; the hosted-TUI probe would otherwise park every kickoff.
    let ready = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_TEST_CODEX_PROMOTE_READY",
        "1".as_ref(),
    );
    let boot = serde_json::from_value(serde_json::json!({"server": {}, "agents": [], "providers": {"claude": {"tui_hosting": false}}})).unwrap();
    crate::services::tui_o::channel_policy::install(&boot).unwrap();
    crate::services::provider_hosting::install_provider_hosting_config(&boot);
    let blocker_anchor = channel + 90;
    let channel = ChannelId::new(channel);
    let seeded = BTreeMap::from([(blocker_anchor, "blocker turn".to_string())]);
    let discord = Discord::start(channel, seeded).await;
    crate::services::discord::internal_api::init(discord.mock.port, None);
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    let own = Arc::get_mut(&mut shared).unwrap();
    own.provider = ProviderKind::Claude;
    own.api_port = discord.mock.port;
    shared.settings.write().await.provider = ProviderKind::Claude;
    let workspace = tempfile::tempdir().unwrap();
    crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "").await;
    {
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.channel_name = Some(format!("start-placeholder-{channel}"));
        session.current_path = Some(workspace.path().display().to_string());
    }
    let provider = ProviderKind::Claude;
    let mut blocker = inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        0,
        0,
        blocker_anchor,
        "subagent report".to_string(),
        None,
        None,
        None,
        None,
        0,
    );
    blocker.turn_source = inflight::TurnSource::ExternalInput;
    inflight::save_inflight_state_create_new(&blocker).expect("blocker row");
    *COUNTED_DISPATCHES.lock().unwrap() = Some((channel.get(), 0));
    Host {
        discord,
        shared,
        provider,
        channel,
        blocker_anchor,
        _workspace: workspace,
        _routing: routing,
        _ready: ready,
        _config: config,
        _root: root,
    }
}

impl Host {
    /// The user's message through the real intake entry, as the local router hands it over.
    async fn intake_result(
        &self,
        message: MessageId,
        uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    ) -> Result<IntakeExecution, Error> {
        let request = IntakeRequest {
            intake_outbox_id: None,
            channel_id: self.channel,
            user_msg_id: message,
            source_message_ids: vec![message],
            busy_followup_retry_user_msg_id: message,
            request_owner: UserId::new(7),
            request_owner_name: "owner".into(),
            user_text: "are you there?".into(),
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            merge_consecutive: false,
            reply_context: None,
            has_reply_boundary: false,
            dm_hint: Some(false),
            turn_kind: TurnKind::Foreground,
            preserve_on_cancel: false,
        };
        let entry =
            execute_intake_turn_core(&self.discord.mock.http, &self.shared, "", request, uploads);
        tokio::time::timeout(Duration::from_secs(30), entry)
            .await
            .expect("intake returns")
    }

    async fn intake(&self, message: MessageId) {
        self.intake_result(message, Vec::new())
            .await
            .expect("a refused start keeps its input instead of failing");
    }

    /// The next queued attempt through the real idle-queue kickoff. A dormant build reports a
    /// refused start as executed, so callers judge the attempt by its effects.
    async fn kickoff(&self) {
        let deps = crate::services::discord::router::IntakeDeps {
            http: &self.discord.mock.http,
            cache: None,
            ctx_for_chained_dispatch: None,
            shared: &self.shared,
            token: "start-placeholder-test",
        };
        let kickoff = queue_dispatch::kickoff::kickoff_idle_queue_channel(
            &deps,
            &self.provider,
            self.channel,
        );
        tokio::time::timeout(Duration::from_secs(30), kickoff)
            .await
            .expect("kickoff returns");
    }

    async fn queued(&self) -> Vec<u64> {
        crate::services::discord::mailbox_snapshot(&self.shared, self.channel)
            .await
            .intervention_queue
            .iter()
            .map(|item| item.message_id.get())
            .collect()
    }

    fn dispatches(&self) -> usize {
        COUNTED_DISPATCHES.lock().unwrap().unwrap().1
    }

    /// The blocker row is still the external turn's, so no attempt replaced it.
    fn blocker_kept(&self) -> bool {
        inflight::load_inflight_state_read_only(&self.provider, self.channel.get()).is_some_and(
            |row| row.user_msg_id == 0 && row.turn_source == inflight::TurnSource::ExternalInput,
        )
    }

    /// Clears the blocker and runs the input to completion: only `anchor` spins meanwhile, then it
    /// holds the one answer (plus its footer) and a later kickoff starts nothing more.
    async fn admitted_start(&self) {
        inflight::clear_inflight_state(&self.provider, self.channel.get());
        let _answer = super::super::super::provider_dispatch::input_result::set_result(
            self.channel.get(),
            ANSWER.to_string(),
        );
        let (capture, submitted) = tokio::sync::oneshot::channel();
        *INPUT_PROMPT_PROBE.lock().unwrap() = Some((self.channel.get(), capture));
        let (entered, release) =
            super::super::super::hold_input_effect_for_tests(self.channel.get());
        let (completed, bridge_completed) = tokio::sync::oneshot::channel();
        *crate::services::discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
            .lock()
            .unwrap() = Some((self.channel, completed));
        self.kickoff().await;
        let wait = Duration::from_secs(30);
        tokio::time::timeout(wait, entered).await.unwrap().unwrap();
        let prompt = tokio::time::timeout(wait, submitted)
            .await
            .unwrap()
            .unwrap();
        assert!(prompt.prompt.contains("are you there?"));
        let [anchor]: [u64; 1] = self
            .discord
            .placeholders()
            .try_into()
            .expect("one admitted placeholder");
        release.send(()).unwrap();
        tokio::time::timeout(wait, bridge_completed)
            .await
            .expect("the admitted turn completes")
            .unwrap();
        self.kickoff().await;
        assert_eq!(self.dispatches(), 1, "the input reached the provider once");
        assert!(
            self.queued().await.is_empty(),
            "the started input left the queue"
        );
        let shown = self.discord.messages();
        assert_eq!(
            shown.get(&self.blocker_anchor).map(String::as_str),
            Some("blocker turn")
        );
        assert!(
            shown[&anchor].contains(ANSWER) && self.discord.placeholders().is_empty(),
            "the anchor carries the answer and nothing spins: {shown:?}"
        );
        let others: Vec<&String> = shown
            .iter()
            .filter(|(id, _)| ![self.blocker_anchor, anchor].contains(id))
            .map(|(_, text)| text)
            .collect();
        assert!(
            others.len() <= 1 && others.iter().all(|text| text.starts_with("-# ")),
            "only the answer's footer follows it: {shown:?}"
        );
    }
}

async fn refused_fresh_starts(attempts: usize) {
    let host = blocked_host(7_290_100).await;
    let message = MessageId::new(7_290_101);
    host.intake(message).await;
    for attempt in 1..=attempts {
        if attempt > 1 {
            host.kickoff().await;
        }
        assert_eq!(
            host.queued().await,
            [message.get()],
            "attempt {attempt} kept the input once"
        );
        assert!(
            host.blocker_kept(),
            "attempt {attempt} was refused by the foreign row"
        );
        assert_eq!(
            host.discord.messages(),
            host.discord.seeded,
            "attempt {attempt} left a message"
        );
        assert_eq!(host.dispatches(), 0, "a refused input reached the provider");
    }
    host.admitted_start().await;
    host.shared.mailboxes.remove_fixture_for_test(host.channel);
}

fn child(test: &str) -> bool {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    api_child(test)
}

#[tokio::test]
async fn repeated_refused_starts_leave_no_placeholder_and_the_admitted_start_keeps_one() {
    if !child(concat!(
        "services::discord::router::message_handler::intake_turn::start_placeholder::tests::",
        "repeated_refused_starts_leave_no_placeholder_and_the_admitted_start_keeps_one"
    )) {
        return;
    }
    refused_fresh_starts(5).await;
}

#[tokio::test]
async fn attachment_failure_releases_the_claim_clock_reaction_and_fresh_anchor() {
    if !child(concat!(
        "services::discord::router::message_handler::intake_turn::start_placeholder::tests::",
        "attachment_failure_releases_the_claim_clock_reaction_and_fresh_anchor"
    )) {
        return;
    }
    let host = blocked_host(7_290_400).await;
    let message = MessageId::new(7_290_401);
    host.shared
        .turn_view_reconciler
        .record_test_reactions(host.discord.mock.http.clone());
    let count = host.shared.restart.global_active.load(Ordering::Relaxed);
    let uploads = vec![
        "test attachment".into();
        crate::services::cluster::attachment_transfer::store::MAX_FILES + 1
    ];
    assert!(
        matches!(host.intake_result(message, uploads).await, Err(error) if error.to_string().contains("too many upload references"))
    );
    let slot = crate::services::discord::mailbox_snapshot(&host.shared, host.channel).await;
    assert!(slot.active_user_message_id.is_none());
    assert_eq!(
        host.shared.restart.global_active.load(Ordering::Relaxed),
        count
    );
    assert!(!host.shared.turn_start_times.contains_key(&host.channel));
    let pending: Vec<_> = host
        .shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target.message_id == message && op.emoji == '⏳')
        .map(|op| op.add)
        .collect();
    assert_eq!(pending, [true, false]);
    assert_eq!(host.discord.messages(), host.discord.seeded);
    assert_eq!(host.dispatches(), 0);
    host.shared.mailboxes.remove_fixture_for_test(host.channel);
}

#[tokio::test]
async fn race_lost_input_keeps_its_queue_marker_without_a_queue_card() {
    if !child(concat!(
        "services::discord::router::message_handler::intake_turn::start_placeholder::tests::",
        "race_lost_input_keeps_its_queue_marker_without_a_queue_card"
    )) {
        return;
    }
    use super::super::race_loss::{QueuedIntakeCause, handle_race_loss_enqueue};
    let host = blocked_host(7_290_500).await;
    let channel = host.channel;
    let message = MessageId::new(7_290_501);
    let http = &host.discord.mock.http;
    host.shared
        .turn_view_reconciler
        .record_test_reactions(http.clone());
    let handle = host.shared.mailbox(channel);
    assert!(
        handle
            .try_start_turn(
                Arc::new(CancelToken::new()),
                UserId::new(7),
                MessageId::new(7_290_499)
            )
            .await
    );
    let route = super::super::adk_thread::resolve(&host.shared, channel, None);
    handle_race_loss_enqueue(
        http,
        &host.shared,
        "",
        &host.provider,
        channel,
        channel,
        TurnKind::Foreground,
        UserId::new(7),
        message,
        "waiting",
        &None,
        false,
        false,
        &[],
        false,
        false,
        QueuedIntakeCause::RaceLoss,
        route,
    )
    .await
    .unwrap();
    assert_eq!(host.queued().await, [message.get()]);
    assert!(
        host.shared
            .queued
            .queued_placeholders
            .get(&(channel, message))
            .is_none()
    );
    let marker: Vec<_> = host
        .shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target.message_id == message && op.emoji == '📬')
        .map(|op| op.add)
        .collect();
    assert_eq!(marker, [true]);
    host.shared.mailboxes.remove_fixture_for_test(channel);
}
