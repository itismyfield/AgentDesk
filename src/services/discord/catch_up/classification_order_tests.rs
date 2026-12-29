#[cfg(test)]
use std::collections::HashSet;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;

use super::api::{CatchUpFetchCursor, CatchUpFetchRequest, FetchError};
#[cfg(test)]
#[path = "i7441_tests.rs"]
pub(in crate::services::chat) mod i7441_tests;
#[cfg(test)]
use super::{
    CatchUpClassification, CatchUpMessageView, MessageId, catch_up_intervention_text,
    classification::classify_catch_up_message,
};
use super::{
    CatchUpDeps, CatchUpDiscordApi, ChannelId, ProviderKind, RuntimeChannelBindingStatus,
    run_catch_up_sweep,
};
use crate::services::chat::ids;
use crate::services::chat::status::UtilityBotUserIdResolution;
#[cfg(test)]
use crate::services::turn_orchestrator::{
    Intervention, MAX_INTERVENTIONS_PER_CHANNEL, retry_prompt_codec::RetryPromptContext,
};

const CURRENT_BOT_ID: u64 = 9_001;
#[cfg(test)]
const INFO_BOT_ID: u64 = 1_481_946_848_290_000_000;
#[cfg(test)]
const ANNOUNCE_BOT_ID: u64 = 1_481_946_848_290_000_001;
#[cfg(test)]
const NOTIFY_BOT_ID: u64 = 1_481_946_848_290_000_002;
#[cfg(test)]
const HUMAN_ID: u64 = 9_002;
#[cfg(test)]
const UNAUTHORIZED_HUMAN_ID: u64 = 9_003;
const OWNER_ID: u64 = 9_006;

#[cfg(all(test, unix))]
#[tokio::test]
async fn restarted_sweep_recognizes_only_our_queue_card_without_importing_its_body() {
    use super::api::SerenityCatchUpDiscordApi;
    use crate::services::chat::terminal::relay_e2e::discord_mock as mock;
    use serde_json::json;
    let state = mock::DiscordMockState::new();
    let channel = ChannelId::new(mock::CHANNEL_ID);
    let alert = crate::domain::outbound::alert_origin::notice("전달 대기\n잠시 기다려 주세요.");
    for (id, bot, text, kind) in [
        (301, mock::BOT_ID, alert.as_str(), 0),
        (302, 123, alert.as_str(), 0),
        (303, mock::BOT_ID, "### 전달 대기", 0),
        (304, mock::BOT_ID, alert.as_str(), 1),
    ] {
        let mut row = mock::history_message_json(id, "", true);
        row["author"]["id"] = json!(bot.to_string());
        row["message_reference"] =
            json!({"type":kind,"message_id":(id-100).to_string(),"channel_id":channel.to_string()});
        row["components"] = json!([{"type":17,"components":[{"type":10,"content":text}]}]);
        state.seed_history_message(row);
    }
    let (proxy, _, server) = mock::start(state).await;
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build(),
    );
    let api = SerenityCatchUpDiscordApi {
        http: &http,
        notices: Default::default(),
    };
    let scanned = api
        .fetch_messages(channel, CatchUpFetchRequest::new(20))
        .await
        .unwrap();
    assert_eq!(scanned.len(), 4);
    assert!(scanned.iter().all(|m| m.content.is_empty()));
    assert_eq!(
        super::classification::noticed_messages(&api, &scanned, Some(mock::BOT_ID)),
        HashSet::from([201])
    );
    server.abort();
}

#[cfg(test)]
fn view(author_id: u64, author_is_bot: bool, age_secs: i64, text: &str) -> CatchUpMessageView {
    CatchUpMessageView {
        message_id: 1_509_118_344_830_000_000,
        author_id,
        author_is_bot,
        deferred_human_rejection: Default::default(),
        age_secs,
        trimmed_text: text.trim().to_string(),
    }
}

#[test]
fn catch_up_human_visible_marker_recovers_and_strips_but_bot_marker_is_rejected() {
    let visible_marker = "[origin=operational_alert]please resume my work";
    let human = view(HUMAN_ID, false, 60, visible_marker);
    let bot = view(ANNOUNCE_BOT_ID, true, 60, visible_marker);

    assert_eq!(
        classify_catch_up_message(
            &human,
            &HashSet::new(),
            &HashSet::new(),
            300,
            &[ANNOUNCE_BOT_ID],
            Some(ANNOUNCE_BOT_ID),
            Some(NOTIFY_BOT_ID),
        ),
        CatchUpClassification::Recover,
        "a human's visible provenance literal must not discard catch-up input"
    );
    assert_eq!(
        catch_up_intervention_text(visible_marker),
        "please resume my work",
        "catch-up must strip the visible provenance literal before enqueueing human text"
    );
    assert_eq!(
        classify_catch_up_message(
            &bot,
            &HashSet::new(),
            &HashSet::new(),
            300,
            &[ANNOUNCE_BOT_ID],
            Some(ANNOUNCE_BOT_ID),
            Some(NOTIFY_BOT_ID),
        ),
        CatchUpClassification::NotAllowed,
        "the same marker must continue to reject an announce-bot sender"
    );
}

#[test]
fn provider_background_subtext_never_recovers_or_becomes_actionable_too_old() {
    use CatchUpClassification::NotAllowed;

    let finished =
        crate::services::chat::cards::TaskCardEvent::from_task_prompt(
            4_912,
            "claude",
            "fixture",
            "<task-notification><task-id>t</task-id><status>completed</status><summary>Background command \"short task\" completed (exit code 0)</summary></task-notification>",
        )
        .footer_only_marker_content();
    for (text, age_secs) in [
        finished.as_str(),
        "-# ⌨️ first \\*\\*bold\\*\\*\n-# second\n-# third",
        "-# ⌨️ tui direct input\n```\nfirst **bold**\nsecond\nthird\n```",
    ]
    .into_iter()
    .flat_map(|text| [60, 3_600].map(|age_secs| (text, age_secs)))
    {
        for (author_id, author_is_bot, expected) in [
            (INFO_BOT_ID, true, NotAllowed),
            (INFO_BOT_ID, false, NotAllowed),
            (NOTIFY_BOT_ID, true, NotAllowed),
        ] {
            let message = view(author_id, author_is_bot, age_secs, text);
            let outcome = classify_catch_up_message(
                &message,
                &HashSet::new(),
                &HashSet::new(),
                300,
                &[INFO_BOT_ID],
                None,
                Some(NOTIFY_BOT_ID),
            );
            assert_eq!(outcome, expected, "age={age_secs}, author={author_id}");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn finished_notice_is_not_recovered_by_the_sweep() {
    use crate::domain::outbound::alert_origin::prepend_inline_operational_alert_origin;

    let finished = prepend_inline_operational_alert_origin("-# ✅ 끝남 · 빌드");
    for phase2 in [false, true] {
        let root = scoped_runtime_root();
        let shared = super::super::make_shared_data_for_tests();
        shared
            .settings
            .write()
            .await
            .allowed_bot_ids
            .push(INFO_BOT_ID);
        let provider = ProviderKind::Claude;
        let channel = ChannelId::new(8_714_001 + u64::from(phase2));
        #[cfg(unix)]
        let _ready = crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel);
        let anchor = message_id_with_age(1, Duration::from_secs(3_700));
        let stale = message_id_with_age(2, Duration::from_secs(3_600));
        let fresh = message_id_with_age(3, Duration::from_secs(60));
        let request = message_id_with_age(4, Duration::from_secs(30));
        write_checkpoint(root.path(), &provider, channel, anchor.get());
        let mut messages = vec![
            discord_message(channel, request, INFO_BOT_ID, true, "빌드 결과 확인해 줘"),
            discord_message(channel, fresh, INFO_BOT_ID, true, &finished),
            discord_message(channel, stale, INFO_BOT_ID, true, &finished),
        ];
        let api = if phase2 {
            messages.push(discord_message(
                channel,
                anchor,
                CURRENT_BOT_ID,
                true,
                "이전 응답",
            ));
            TestCatchUpApi::new(Vec::new()).with_phase2_messages(messages)
        } else {
            TestCatchUpApi::new(messages)
        };

        run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

        assert_eq!(
            queued_sources(&shared, channel).await,
            [request],
            "phase2={phase2}"
        );
        assert!(
            api.dead_letters.lock().unwrap().is_empty(),
            "phase2={phase2}"
        );
        assert!(api.expired.lock().unwrap().is_empty(), "phase2={phase2}");
    }
}

#[cfg(test)]
type ScopedRuntimeRoot = crate::config::TestRuntimeRootGuard;

#[cfg(test)]
pub(super) fn scoped_runtime_root() -> ScopedRuntimeRoot {
    ScopedRuntimeRoot::with_isolated_config()
}

#[cfg(test)]
pub(super) fn message_id_with_age(sequence: u64, age: Duration) -> MessageId {
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    let age_ms = i64::try_from(age.as_millis()).expect("test age fits in i64 millis");
    let timestamp_ms = chrono::Utc::now().timestamp_millis() - age_ms;
    let discord_ms = u64::try_from(timestamp_ms - DISCORD_EPOCH_MS)
        .expect("test timestamp must be after Discord epoch");
    MessageId::new((discord_ms << 22) | sequence)
}

#[cfg(test)]
pub(super) fn discord_message(
    channel_id: ChannelId,
    message_id: MessageId,
    author_id: u64,
    author_is_bot: bool,
    text: &str,
) -> serenity::Message {
    let mut author = serenity::User::default();
    author.id = serenity::UserId::new(author_id);
    author.name = format!("user-{author_id}");
    author.bot = author_is_bot;

    let mut message = serenity::Message::default();
    message.id = ids::sdk_message(message_id);
    message.channel_id = ids::sdk_channel(channel_id);
    message.author = author;
    message.content = text.to_string();
    message.timestamp = message.id.created_at();
    message
}

pub(super) fn write_checkpoint(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: ChannelId,
    checkpoint: u64,
) {
    let path = checkpoint_path(root, provider, channel_id);
    std::fs::create_dir_all(path.parent().expect("last-message provider dir"))
        .expect("create last-message provider dir");
    std::fs::write(path, checkpoint.to_string()).expect("write last-message checkpoint");
    let progress = serde_json::json!({
        "version": 1, "provider": provider.as_str(), "channel_id": channel_id.get(),
        "after": checkpoint, "origin": "observed_frontier",
    });
    std::fs::write(
        checkpoint_path(root, provider, channel_id).with_extension("sweep.json"),
        progress.to_string(),
    )
    .expect("seed scanner checkpoint");
}

fn checkpoint_path(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> std::path::PathBuf {
    root.join("runtime")
        .join("last_message")
        .join(provider.as_str())
        .join(format!("{}.txt", channel_id.get()))
}

#[cfg(test)]
fn write_role_map(root: &std::path::Path, provider: &ProviderKind, channel_id: ChannelId) {
    crate::services::chat::agentdesk_config::write_bindings_for_test(
        root,
        serde_json::json!([{"id": "adk-cc", "name": "Catch up", "provider": provider.as_str(),
            "channels": {provider.as_str(): {"id": channel_id.to_string(), "prompt_file": "prompt.md"}}}]),
    );
}

type ScriptedHistoryFetches = Mutex<VecDeque<Result<Vec<serenity::Message>, String>>>;

struct TestCatchUpApi {
    fetch_http: Option<Arc<serenity::Http>>,
    history_http: Option<Arc<serenity::Http>>,
    http: Option<Arc<serenity::Http>>,
    expired: Mutex<Vec<(ChannelId, u64, String)>>,
    current_user_id: Option<u64>,
    messages: Vec<serenity::Message>,
    phase2_messages: Option<Vec<serenity::Message>>,
    scripted_fetches: Option<ScriptedHistoryFetches>,
    fetch_calls: AtomicUsize,
    dead_letters: Arc<Mutex<Vec<crate::db::relay_dead_letter::RelayDeadLetterRecord>>>,
    command_resolution: UtilityBotUserIdResolution,
    notify_resolution: UtilityBotUserIdResolution,
    fail_dead_letter: bool,
}

impl TestCatchUpApi {
    fn new(messages: Vec<serenity::Message>) -> Self {
        Self {
            fetch_http: None,
            history_http: None,
            http: None,
            expired: Mutex::default(),
            current_user_id: Some(CURRENT_BOT_ID),
            messages,
            phase2_messages: None,
            scripted_fetches: None,
            fetch_calls: AtomicUsize::new(0),
            dead_letters: Arc::new(Mutex::new(Vec::new())),
            command_resolution: UtilityBotUserIdResolution::Unconfigured,
            notify_resolution: UtilityBotUserIdResolution::Unconfigured,
            fail_dead_letter: false,
        }
    }

    #[cfg(test)]
    fn with_utility_bot_ids(
        mut self,
        command_bot_id: Option<u64>,
        notify_bot_id: Option<u64>,
    ) -> Self {
        self.command_resolution = command_bot_id.map_or(
            UtilityBotUserIdResolution::Unconfigured,
            UtilityBotUserIdResolution::Resolved,
        );
        self.notify_resolution = notify_bot_id.map_or(
            UtilityBotUserIdResolution::Unconfigured,
            UtilityBotUserIdResolution::Resolved,
        );
        self
    }

    #[cfg(test)]
    fn with_utility_bot_resolutions(
        mut self,
        command_resolution: UtilityBotUserIdResolution,
        notify_resolution: UtilityBotUserIdResolution,
    ) -> Self {
        self.command_resolution = command_resolution;
        self.notify_resolution = notify_resolution;
        self
    }

    #[cfg(test)]
    fn with_phase2_messages(mut self, messages: Vec<serenity::Message>) -> Self {
        self.phase2_messages = Some(messages);
        self
    }

    #[cfg(test)]
    fn with_scripted_fetches(
        mut self,
        fetches: Vec<Result<Vec<serenity::Message>, String>>,
    ) -> Self {
        self.scripted_fetches = Some(Mutex::new(fetches.into()));
        self
    }
}

impl CatchUpDiscordApi for TestCatchUpApi {
    fn discord_http(&self) -> Option<&Arc<serenity::Http>> {
        self.history_http.as_ref().or(self.http.as_ref())
    }

    fn current_user_id(&self) -> BoxFuture<'_, Result<Option<u64>, String>> {
        Box::pin(async move { Ok(self.current_user_id) })
    }

    fn resolve_runtime_channel_binding_status<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, RuntimeChannelBindingStatus> {
        Box::pin(async move {
            if let Some(http) = &self.http {
                return super::super::resolve_runtime_channel_binding_status(
                    &http.into(),
                    provider,
                    channel_id,
                )
                .await;
            }
            RuntimeChannelBindingStatus::Owned
        })
    }

    fn fetch_messages(
        &self,
        channel_id: ChannelId,
        request: CatchUpFetchRequest,
    ) -> BoxFuture<'_, Result<Vec<serenity::Message>, FetchError>> {
        Box::pin(async move {
            if let Some(http) = &self.fetch_http {
                return super::api::SerenityCatchUpDiscordApi {
                    http,
                    notices: Default::default(),
                }
                .fetch_messages(channel_id, request)
                .await;
            }
            if self.http.is_some() {
                return Ok(self
                    .messages
                    .iter()
                    .filter(|msg| {
                        ids::channel_id(msg.channel_id) == channel_id
                            && match request.cursor {
                                Some(CatchUpFetchCursor::Before(id)) => msg.id.get() < id,
                                Some(CatchUpFetchCursor::After(id)) => msg.id.get() > id,
                                None => true,
                            }
                    })
                    .take(request.limit.into())
                    .cloned()
                    .collect());
            }
            let call = self.fetch_calls.fetch_add(1, Ordering::Relaxed);
            if let Some(fetches) = &self.scripted_fetches {
                return fetches
                    .lock()
                    .expect("scripted fetch lock")
                    .pop_front()
                    .expect("scripted fetch response")
                    .map_err(Into::into);
            }
            Ok(if call > 0 {
                self.phase2_messages
                    .as_ref()
                    .unwrap_or(&self.messages)
                    .clone()
            } else {
                self.messages.clone()
            })
        })
    }

    fn reply_to_expired<'a>(
        &'a self,
        original: &'a serenity::Message,
        notice: String,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.expired.lock().unwrap().push((
                ids::channel_id(original.channel_id),
                original.id.get(),
                notice,
            ))
        })
    }

    fn record_too_old_dead_letter<'a>(
        &'a self,
        pool: Option<&'a sqlx::PgPool>,
        record: crate::db::relay_dead_letter::RelayDeadLetterRecord,
    ) -> BoxFuture<'a, Option<crate::db::relay_dead_letter::TooOldRecordOutcome>> {
        Box::pin(async move {
            self.dead_letters
                .lock()
                .expect("dead-letter capture lock")
                .push(record.clone());
            if self.fail_dead_letter {
                return None;
            }
            if pool.is_some() {
                crate::db::relay_dead_letter::record_too_old(pool, record).await
            } else {
                Some(crate::db::relay_dead_letter::TooOldRecordOutcome::Inserted)
            }
        })
    }

    fn utility_bot_user_ids<'a>(
        &'a self,
        _shared: &'a super::SharedData,
    ) -> BoxFuture<'a, (UtilityBotUserIdResolution, UtilityBotUserIdResolution)> {
        Box::pin(async move { (self.command_resolution, self.notify_resolution) })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn production_two_scan_retries_unavailable_announce_then_recovers() {
    two_scans_with_command_outage(scoped_runtime_root(), None).await;
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_command_id_preserves_handoff_until_resolved_pg() {
    let root = scoped_runtime_root();
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "handoff_retry",
        "recover handoff",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    two_scans_with_command_outage(root, Some(pool.clone())).await;
    pool.close().await;
    db.drop().await;
}

#[cfg(test)]
async fn two_scans_with_command_outage(root: ScopedRuntimeRoot, pool: Option<sqlx::PgPool>) {
    let shared = super::super::make_shared_data_for_tests_with_storage(pool);
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_453_007);
    #[cfg(unix)]
    let _ready = crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel_id);
    let announce_message_id = message_id_with_age(1, Duration::from_secs(30));
    let initial_checkpoint = announce_message_id.get() - 1;
    write_checkpoint(root.path(), &provider, channel_id, initial_checkpoint);
    let mut message = discord_message(channel_id, announce_message_id, ANNOUNCE_BOT_ID, true, "");
    let expected = if let Some(pool) = shared.pg_pool.as_ref() {
        let input = "↪ alice → bob · 요청\n\n> 확인\n\n──────────\n📨 **회신 필수 계약**";
        let scope = format!("{}:retry", channel_id.get());
        super::super::http::handoff_input(pool, &scope, Some(input), None)
            .await
            .unwrap();
        message.components = serde_json::from_value(serde_json::json!([
            {"type":1, "components":[{"type":2,"style":2,"disabled":true,"label":"에이전트 요청","custom_id":"agentdesk:handoff:retry"}]}
        ])).unwrap();
        input
    } else {
        let plain = "PM triage: inspect the stalled workflow";
        message.content = plain.into();
        plain
    };

    let first_api = TestCatchUpApi::new(vec![message.clone()]);
    let first_api = first_api.with_utility_bot_resolutions(
        UtilityBotUserIdResolution::Unavailable,
        UtilityBotUserIdResolution::Unconfigured,
    );
    run_catch_up_sweep(CatchUpDeps::new(&first_api, &shared, &provider)).await;

    assert!(
        shared
            .last_message_ids
            .get(&channel_id)
            .is_none_or(|checkpoint| *checkpoint < announce_message_id.get()),
        "the first scan must leave the checkpoint before the unverified request"
    );
    let first_retry = shared
        .catch_up_retry_pending
        .get(&channel_id)
        .expect("identity uncertainty must preserve a bounded retry");
    assert_eq!(first_retry.checkpoint, initial_checkpoint);
    drop(first_retry);
    assert!(
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel_id)
            .await
            .is_empty(),
        "the unavailable scan must neither lose nor prematurely enqueue the message"
    );

    let pending_retry_channels = HashSet::from([channel_id]);
    let second_api = TestCatchUpApi::new(vec![message]);
    let second_api = second_api.with_utility_bot_resolutions(
        UtilityBotUserIdResolution::Resolved(ANNOUNCE_BOT_ID),
        UtilityBotUserIdResolution::Unconfigured,
    );
    run_catch_up_sweep(
        CatchUpDeps::new(&second_api, &shared, &provider)
            .with_pending_retry_channels(&pending_retry_channels),
    )
    .await;

    let mailbox =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel_id)
            .await;
    assert_eq!(
        mailbox
            .iter()
            .map(|intervention| intervention.message_id)
            .collect::<Vec<_>>(),
        vec![announce_message_id],
        "the resolved scan must recover the exact request once"
    );
    assert_eq!(mailbox[0].text, expected);
    assert_eq!(
        shared.last_message_ids.get(&channel_id).map(|id| *id),
        Some(announce_message_id.get())
    );
    assert!(!shared.catch_up_retry_pending.contains_key(&channel_id));
}

#[tokio::test(flavor = "current_thread")]
async fn recent_partial_page_failure_preserves_gap_then_recovers_older_human() {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_453_010);
    #[cfg(unix)]
    let _ready = crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel_id);
    write_role_map(root.path(), &provider, channel_id);
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }

    let newest_terminal_id = message_id_with_age(3, Duration::from_secs(30));
    let buried_human_id = message_id_with_age(2, Duration::from_secs(120));
    let age_boundary_bot_id = message_id_with_age(1, Duration::from_secs(360));
    let newest_terminal = discord_message(
        channel_id,
        newest_terminal_id,
        INFO_BOT_ID,
        true,
        "informational terminal-only page",
    );
    let buried_human = discord_message(
        channel_id,
        buried_human_id,
        HUMAN_ID,
        false,
        "page 2 user request",
    );
    let age_boundary_bot = discord_message(
        channel_id,
        age_boundary_bot_id,
        INFO_BOT_ID,
        true,
        "older non-actionable boundary",
    );

    let first_api = TestCatchUpApi::new(Vec::new());
    let first_api = first_api.with_scripted_fetches(vec![
        Ok(vec![newest_terminal.clone()]),
        Err("transient page 2 failure".to_string()),
        Ok(Vec::new()),
    ]);
    run_catch_up_sweep(CatchUpDeps::new(&first_api, &shared, &provider)).await;

    assert!(
        shared.last_message_ids.get(&channel_id).is_none(),
        "a newer terminal-only partial page must not create a durable frontier past the unknown gap"
    );
    assert!(
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel_id)
            .await
            .is_empty(),
        "an incomplete Recent batch is retried as a whole rather than partially committed"
    );
    assert!(
        first_api
            .dead_letters
            .lock()
            .expect("dead-letter capture lock")
            .is_empty()
    );
    assert_eq!(
        first_api.fetch_calls.load(Ordering::Relaxed),
        2,
        "phase 2 must not bypass an incomplete Recent lower gap"
    );

    let second_api = TestCatchUpApi::new(Vec::new());
    let second_api = second_api.with_scripted_fetches(vec![
        Ok(vec![newest_terminal]),
        Ok(vec![buried_human, age_boundary_bot]),
        Ok(Vec::new()),
    ]);
    run_catch_up_sweep(CatchUpDeps::new(&second_api, &shared, &provider)).await;

    let mailbox =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel_id)
            .await;
    assert_eq!(
        mailbox
            .iter()
            .map(|intervention| intervention.message_id)
            .collect::<Vec<_>>(),
        vec![buried_human_id],
        "the next complete Recent scan must recover the human hidden behind the failed page"
    );
    assert_eq!(
        shared.last_message_ids.get(&channel_id).map(|id| *id),
        Some(newest_terminal_id.get()),
        "only the complete oldest-first batch may advance the settled frontier"
    );
}

#[cfg(test)]
#[path = "too_old_drop_pg_tests.rs"]
mod too_old_drop_pg_tests;

#[cfg(test)]
async fn queued_sources(
    shared: &crate::services::chat::SharedData,
    channel_id: ChannelId,
) -> Vec<MessageId> {
    crate::services::chat::catch_up::fixtures::queued_items_for_tests(shared, channel_id)
        .await
        .iter()
        .flat_map(|intervention| intervention.source_message_ids.clone())
        .collect()
}

#[cfg(test)]
fn queued_intervention(message_id: MessageId, index: usize) -> Intervention {
    use crate::services::turn_orchestrator::test_support::queue_input;
    queue_input(
        message_id.get(),
        HUMAN_ID,
        super::runtime_store::process_generation(),
        format!("already queued {index}"),
        Instant::now,
    )
}

#[tokio::test(flavor = "current_thread")]
async fn queue_membership_alone_does_not_advance_the_phase2_checkpoint() {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_453_016);
    #[cfg(unix)]
    let _ready = crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel_id);
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }

    let bot_id = message_id_with_age(1, Duration::from_secs(300));
    let queued_id = message_id_with_age(2, Duration::from_secs(120));
    let fresh_id = message_id_with_age(3, Duration::from_secs(30));
    write_checkpoint(root.path(), &provider, channel_id, bot_id.get());

    for index in 0..MAX_INTERVENTIONS_PER_CHANNEL {
        let id = if index == 0 {
            queued_id
        } else {
            MessageId::new(8_100_000_000_000_000_000 + index as u64)
        };
        super::fixtures::seed_queue_for_tests(
            &shared,
            &provider,
            channel_id,
            queued_intervention(id, index),
        )
        .await;
    }

    let api = TestCatchUpApi::new(Vec::new());
    let api = api.with_phase2_messages(vec![
        discord_message(
            channel_id,
            fresh_id,
            HUMAN_ID,
            false,
            "newer unanswered request",
        ),
        discord_message(
            channel_id,
            queued_id,
            HUMAN_ID,
            false,
            "queued but never dispatched",
        ),
        discord_message(
            channel_id,
            bot_id,
            CURRENT_BOT_ID,
            true,
            "previous bot response",
        ),
    ]);
    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

    assert!(
        api.fetch_calls.load(Ordering::Relaxed) >= 2,
        "phase 2 must have run its own fetch"
    );
    let retry = shared
        .catch_up_retry_pending
        .get(&channel_id)
        .expect("the capacity-blocked fresh message must stay recoverable");
    assert_eq!(
        retry.checkpoint,
        bot_id.get(),
        "queue membership is not evidence of dispatch and must not move the checkpoint"
    );
    assert!(
        retry.checkpoint < queued_id.get(),
        "a checkpoint at or past the queued message forecloses its recovery"
    );
    assert!(
        shared.last_message_ids.get(&channel_id).is_none(),
        "a scan that recovered nothing must not establish a durable frontier"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn phase1_unauthorized_human_is_not_enqueued() {
    for (channel, author, age) in [
        (4_604_201, HUMAN_ID, 30),
        (4_604_205, UNAUTHORIZED_HUMAN_ID, 3_600),
    ] {
        let root = scoped_runtime_root();
        let shared = super::super::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(channel);
        #[cfg(unix)]
        let _ready =
            crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel_id);
        let message_id = message_id_with_age(1, Duration::from_secs(age));
        write_checkpoint(root.path(), &provider, channel_id, message_id.get() - 1);
        let api = TestCatchUpApi::new(vec![discord_message(
            channel_id,
            message_id,
            author,
            false,
            "미인가 사용자의 복구 요청",
        )])
        .with_utility_bot_ids(Some(ANNOUNCE_BOT_ID), Some(NOTIFY_BOT_ID));

        run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

        assert!(
            crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel_id)
                .await
                .is_empty(),
            "unauthorized input at age {age} must not become recovery work"
        );
        assert!(
            api.dead_letters.lock().unwrap().is_empty(),
            "unauthorized input at age {age} must not enter the dead-letter store"
        );
        assert_eq!(
            shared.last_message_ids.get(&channel_id).map(|id| *id),
            Some(message_id.get()),
            "the terminal refusal still moves the frontier"
        );
        assert!(!shared.catch_up_retry_pending.contains_key(&channel_id));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn phase2_unauthorized_human_is_not_enqueued() {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_604_204);
    #[cfg(unix)]
    let _ready = crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel_id);
    let bot_id = message_id_with_age(1, Duration::from_secs(300));
    let fresh_id = message_id_with_age(2, Duration::from_secs(30));
    write_checkpoint(root.path(), &provider, channel_id, bot_id.get());

    let api = TestCatchUpApi::new(Vec::new());
    let api = api.with_phase2_messages(vec![
        discord_message(
            channel_id,
            fresh_id,
            HUMAN_ID,
            false,
            "미인가 사용자의 phase 2 요청",
        ),
        discord_message(
            channel_id,
            bot_id,
            CURRENT_BOT_ID,
            true,
            "previous bot response",
        ),
    ]);

    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

    assert!(
        api.fetch_calls.load(Ordering::Relaxed) >= 2,
        "phase 2 must have run its own fetch"
    );
    let mailbox =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel_id)
            .await;
    assert!(
        mailbox.is_empty(),
        "phase 2 must keep refusing an unauthorized author"
    );
}

#[cfg(test)]
async fn assert_catch_up_human_mentions_are_skipped(phase2: bool) {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(HUMAN_ID);
        settings.allowed_bot_ids.push(INFO_BOT_ID);
    }
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(8_776_001 + u64::from(phase2));
    #[cfg(unix)]
    let _ready = crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel);
    let bot_anchor = message_id_with_age(1, Duration::from_secs(720));
    let aged_id = message_id_with_age(1, Duration::from_secs(660));
    let mention_id = message_id_with_age(1, Duration::from_secs(30));
    let plain_id = MessageId::new(mention_id.get() + 1);
    let bot_mention_id = MessageId::new(mention_id.get() + 2);
    let allowed_mention_id = MessageId::new(mention_id.get() + 3);
    let notify_mention_id = if phase2 {
        message_id_with_age(1, Duration::from_secs(420))
    } else {
        MessageId::new(mention_id.get() + 4)
    };
    let announce_id = MessageId::new(mention_id.get() + 5);
    let allowed_id = MessageId::new(mention_id.get() + 6);
    write_checkpoint(root.path(), &provider, channel, bot_anchor.get());

    let mut human = serenity::User::default();
    human.id = serenity::UserId::new(UNAUTHORIZED_HUMAN_ID);
    let mut aged = discord_message(channel, aged_id, HUMAN_ID, false, "<@9003> old chat");
    aged.mentions.push(human.clone());
    let mut mention = discord_message(channel, mention_id, HUMAN_ID, false, "<@9003> human chat");
    mention.mentions.push(human.clone());
    let plain = discord_message(channel, plain_id, HUMAN_ID, false, "run the normal request");
    let reply_id = MessageId::new(mention_id.get() + 7);
    let mut self_reply = discord_message(channel, reply_id, HUMAN_ID, false, "one more detail");
    self_reply.kind = serenity::model::channel::MessageType::InlineReply;
    self_reply.message_reference = Some((&plain).into());
    self_reply.referenced_message = Some(Box::new(plain.clone()));
    let targets = [
        (ANNOUNCE_BOT_ID, bot_mention_id),
        (INFO_BOT_ID, allowed_mention_id),
    ];
    let reply = |(author, id): (u64, MessageId)| {
        let mut bot = serenity::User::default();
        bot.id = serenity::UserId::new(author);
        let mut message = discord_message(
            channel,
            id,
            HUMAN_ID,
            false,
            &format!("<@{author}> run this"),
        );
        message.kind = serenity::model::channel::MessageType::InlineReply;
        let deleted = MessageId::new(bot_anchor.get() - 1);
        message.message_reference = (id == bot_mention_id)
            .then(|| (ids::sdk_channel(channel), ids::sdk_message(deleted)).into());
        message.mentions.push(bot);
        message
    };
    let notify_reply = reply((NOTIFY_BOT_ID, notify_mention_id));
    let anchor = || {
        discord_message(
            channel,
            bot_anchor,
            CURRENT_BOT_ID,
            true,
            "previous bot response",
        )
    };
    let unavailable = if phase2 {
        TestCatchUpApi::new(Vec::new()).with_scripted_fetches(vec![
            Err("phase 1 fetch unavailable".into()),
            Ok(vec![notify_reply.clone(), anchor()]),
        ])
    } else {
        TestCatchUpApi::new(vec![notify_reply.clone()])
    }
    .with_utility_bot_resolutions(
        UtilityBotUserIdResolution::Resolved(ANNOUNCE_BOT_ID),
        UtilityBotUserIdResolution::Unavailable,
    );
    run_catch_up_sweep(CatchUpDeps::new(&unavailable, &shared, &provider)).await;
    assert!(
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel)
            .await
            .is_empty()
    );
    assert!(unavailable.dead_letters.lock().unwrap().is_empty());
    assert!(
        shared
            .last_message_ids
            .get(&channel)
            .is_none_or(|id| *id < notify_mention_id.get())
    );
    assert!(shared.catch_up_retry_pending.contains_key(&channel));

    let mut announce = discord_message(
        channel,
        announce_id,
        ANNOUNCE_BOT_ID,
        false,
        "<@9003> inspect the handoff",
    );
    let mut allowed = discord_message(
        channel,
        allowed_id,
        INFO_BOT_ID,
        false,
        "DISPATCH:1f3c2b1a-0000-4000-8000-000000000000 <@9003>",
    );
    for message in [&mut announce, &mut allowed] {
        message.kind = serenity::model::channel::MessageType::InlineReply;
        message.mentions.push(human.clone());
    }
    let mut messages = vec![self_reply, allowed, announce];
    if !phase2 {
        messages.push(notify_reply.clone());
    }
    messages.extend(targets.into_iter().rev().map(reply));
    messages.extend([plain, mention, aged]);
    let mut api = if phase2 {
        messages.push(anchor());
        TestCatchUpApi::new(vec![notify_reply]).with_phase2_messages(messages)
    } else {
        TestCatchUpApi::new(messages)
    }
    .with_utility_bot_ids(Some(ANNOUNCE_BOT_ID), Some(NOTIFY_BOT_ID));

    let history = (!phase2)
        .then(|| axum::Json(vec![anchor()]))
        .ok_or(axum::http::StatusCode::NOT_FOUND);
    let app = axum::Router::new().fallback(move || async move { history });
    let (http, server) = serve_discord_api(app).await;
    api.history_http = Some(http);
    let retry_channels = HashSet::from([channel]);
    run_catch_up_sweep(
        CatchUpDeps::new(&api, &shared, &provider).with_pending_retry_channels(&retry_channels),
    )
    .await;
    server.abort();

    let mailbox =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel).await;
    let queued: Vec<_> = mailbox
        .iter()
        .flat_map(|item| item.source_message_ids.iter().copied())
        .collect();
    let mut expected = [
        reply_id,
        plain_id,
        bot_mention_id,
        allowed_mention_id,
        notify_mention_id,
    ];
    expected.sort_unstable();
    assert_eq!(queued, expected, "phase2={phase2}");
    for item in &mailbox {
        let context = RetryPromptContext::restore(item.reply_context.clone());
        if item.message_id == reply_id {
            assert_eq!(item.text, "one more detail");
            assert!(context.may_select());
            let quote = context.raw.expect("missing recovered quote");
            assert!(quote.contains("Author: user-9002\nContent: run the normal request"));
            assert_eq!(quote.contains("previous bot response"), !phase2);
        } else {
            assert!(context.raw.is_none());
        }
        if item.message_id == bot_mention_id {
            assert_eq!(item.text, format!("<@{ANNOUNCE_BOT_ID}> run this"));
        }
    }
    assert!(api.dead_letters.lock().unwrap().is_empty());
    assert_eq!(
        shared.last_message_ids.get(&channel).map(|id| *id),
        Some(reply_id.get())
    );
    assert!(!shared.catch_up_retry_pending.contains_key(&channel));
}

#[tokio::test(flavor = "current_thread")]
async fn catch_up_human_mentions_phase1() {
    for phase2 in [false, true] {
        assert_catch_up_human_mentions_are_skipped(phase2).await;
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
enum OwnerlessGrant {
    AllowAll,
    Listed,
}

#[cfg(test)]
async fn grant_human(shared: &super::SharedData, grant: OwnerlessGrant, owner: Option<u64>) {
    let mut settings = shared.settings.write().await;
    settings.owner_user_id = owner;
    match grant {
        OwnerlessGrant::AllowAll => settings.allow_all_users = true,
        OwnerlessGrant::Listed => settings.allowed_user_ids = vec![HUMAN_ID],
    }
}

#[cfg(test)]
struct OwnerGateSweep {
    human_message_id: MessageId,
    queued: Vec<MessageId>,
    last_message_id: Option<u64>,
    retry_pending: bool,
}

#[cfg(test)]
async fn phase1_owner_gate_sweep(
    channel_id: ChannelId,
    grant: OwnerlessGrant,
    owner: Option<u64>,
) -> OwnerGateSweep {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    #[cfg(unix)]
    let _ready = super::fixtures::ready_for_recovery_tests(channel_id);
    let human_message_id = message_id_with_age(1, Duration::from_secs(30));
    write_checkpoint(
        root.path(),
        &provider,
        channel_id,
        human_message_id.get() - 1,
    );
    grant_human(&shared, grant, owner).await;

    let api = TestCatchUpApi::new(vec![discord_message(
        channel_id,
        human_message_id,
        HUMAN_ID,
        false,
        "owner 미설정 구성의 복구 요청",
    )]);
    let api = api.with_utility_bot_ids(Some(ANNOUNCE_BOT_ID), Some(NOTIFY_BOT_ID));
    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

    let mailbox =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel_id)
            .await;
    OwnerGateSweep {
        human_message_id,
        queued: mailbox
            .iter()
            .map(|intervention| intervention.message_id)
            .collect(),
        last_message_id: shared.last_message_ids.get(&channel_id).map(|id| *id),
        retry_pending: shared.catch_up_retry_pending.contains_key(&channel_id),
    }
}

#[cfg(test)]
async fn assert_phase1_owner_gate(grant: OwnerlessGrant, channel_id: u64) {
    let refused = phase1_owner_gate_sweep(ChannelId::new(channel_id), grant, None).await;
    assert!(
        refused.queued.is_empty(),
        "{grant:?} without an owner must not become phase-1 recovery work, got {:?}",
        refused.queued
    );
    assert_eq!(
        refused.last_message_id,
        Some(refused.human_message_id.get()),
        "{grant:?}: a terminally refused message must retire on the settled frontier"
    );
    assert!(
        !refused.retry_pending,
        "{grant:?}: authorization refusal must not arm a retry"
    );

    let control =
        phase1_owner_gate_sweep(ChannelId::new(channel_id + 1), grant, Some(OWNER_ID)).await;
    assert_eq!(
        control.queued,
        vec![control.human_message_id],
        "{grant:?} with only the owner added must recover the same message in phase 1"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn phase1_ownerless_allow_all_human_is_not_enqueued() {
    assert_phase1_owner_gate(OwnerlessGrant::AllowAll, 4_605_901).await;
    assert_phase1_owner_gate(OwnerlessGrant::Listed, 4_605_903).await;
}

#[cfg(test)]
#[path = "frontier_sweep_tests.rs"]
mod frontier_sweep_tests;

#[cfg(test)]
#[path = "handled_command_tests.rs"]
mod handled_command_tests;

#[path = "injected_catch_up_tests.rs"]
pub mod injected_catch_up_tests;

#[cfg(test)]
#[path = "slash_message_tests.rs"]
mod slash_message_tests;

pub fn agy_boot(
    channel: u64,
    local: &str,
) -> crate::services::tui_o::cutover::test_override::ChannelsGuard {
    use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster":{"enabled":true,"instance_id":local,"gateway_preferred_instance_id":"book"},
        "agents":[{"id":"one","name":"One","channels":{"agy":channel.to_string()}}],
        "agy_acp":{"enabled":true},
        "tui_o":{"writer":{"channels":[channel],"all_tui":false}}
    }))
    .unwrap();
    crate::services::agy_acp::install(&config);
    test_override::force_boot(BootChannels::validate(&config).unwrap())
}

#[tokio::test(flavor = "current_thread")]
async fn agy_handback_recovers_only_unanswered_and_notifies_expiry_once_pg() {
    use crate::db::turns::{
        TerminalOutcome, TurnReceipt, discord_delivery_origin, discord_turn_id, record_turn_receipt,
    };
    if !crate::services::tui_o::cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::agy_handback_recovers_only_unanswered_and_notifies_expiry_once_pg"
    )) {
        return;
    }
    let root = scoped_runtime_root();
    let channel = ChannelId::new(10_203_001);
    let provider = ProviderKind::Antigravity;
    let _boot = agy_boot(channel.get(), "book");
    let db =
        crate::db::dispatch_test_db::DispatchPostgresTestDb::create("agy_handback", "agy handback")
            .await;
    let pool = db.connect_and_migrate().await;
    let mut shared = super::super::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    shared.settings.write().await.owner_user_id = Some(HUMAN_ID);
    let expired = message_id_with_age(1, Duration::from_secs(26 * 3600));
    let expired_again = message_id_with_age(4, Duration::from_secs(25 * 3600));
    let done = message_id_with_age(2, Duration::from_secs(3700));
    let pending = message_id_with_age(3, Duration::from_secs(3600));
    write_checkpoint(root.path(), &provider, channel, expired.get() - 1);
    record_turn_receipt(
        &pool,
        &TurnReceipt {
            turn_id: &discord_turn_id(channel.get(), done.get()),
            channel_id: &channel.to_string(),
            agent_id: None,
            provider: provider.as_str(),
            session_key: None,
            started_at: None,
            consumed_origin_ids: &[discord_delivery_origin(channel.get(), done.get())],
            outcome: TerminalOutcome::Completed,
            confirmed_at: chrono::Utc::now(),
        },
    )
    .await
    .unwrap();
    let cancelled = message_id_with_age(5, Duration::from_secs(1800));
    let cleared = message_id_with_age(6, Duration::from_secs(1200));
    for id in [cancelled, cleared] {
        super::fixtures::seed_queue_for_tests(
            &shared,
            &provider,
            channel,
            queued_intervention(id, usize::from(id == cleared)),
        )
        .await;
    }
    let result = super::super::queue::mailbox_cancel_queued_primary_message(
        &shared, &provider, channel, cancelled,
    )
    .await;
    assert!(result.persistence_error.is_none());
    assert_eq!(result.removed.unwrap().message_id, cancelled);
    let report = super::super::queue::mailbox_cancel_all_waiting(&shared, &provider, channel).await;
    assert!(report.error.is_none());
    assert!(report.queued.iter().any(|input| input.id == cleared.get()));
    let api = TestCatchUpApi::new(
        [cleared, cancelled, pending, done, expired_again, expired]
            .into_iter()
            .map(|id| discord_message(channel, id, HUMAN_ID, false, &format!("request {id}")))
            .collect(),
    );
    for _ in 0..2 {
        run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;
        assert_eq!(queued_sources(&shared, channel).await, [pending]);
        let notice = "⚠️ 24시간 안에 처리하지 못한 agy 요청 1건을 실행하지 않았습니다. 필요하면 다시 보내주세요.";
        assert_eq!(
            *api.expired.lock().unwrap(),
            [
                (channel, expired.get(), notice.to_owned()),
                (channel, expired_again.get(), notice.to_owned())
            ]
        );
        assert_eq!(
            api.dead_letters.lock().unwrap()[0].message_id,
            Some(expired.to_string())
        );
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(test)]
async fn active_agy_thread(
    parent: u64,
    thread: ChannelId,
) -> (Arc<serenity::Http>, tokio::task::JoinHandle<()>) {
    let (http, server, _) = recording_thread(parent, thread, None).await;
    (http, server)
}

#[cfg(test)]
async fn recording_thread(
    parent: u64,
    thread: ChannelId,
    standalone_bot: Option<u64>,
) -> (
    Arc<serenity::Http>,
    tokio::task::JoinHandle<()>,
    Arc<Mutex<Vec<String>>>,
) {
    let posts = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&posts);
    let created = chrono::Utc::now() - chrono::Duration::hours(2);
    let guild = serde_json::json!({"id":"42","name":"fixture","owner":true,"permissions":"0","features":[]});
    let threads = serde_json::json!({"threads":[{"id":thread.to_string(),"parent_id":parent.to_string(),"guild_id":"42","name":"new","type":11,
        "thread_metadata":{"archived":false,"locked":false,"auto_archive_duration":1440,
            "archive_timestamp":created,"create_timestamp":created}
    }],"members":[],"has_more":false});
    let app = axum::Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri, body: axum::body::Bytes| async move {
        if method == axum::http::Method::POST {
            let sent: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            recorded
                .lock()
                .unwrap()
                .push(sent["content"].as_str().unwrap_or_default().to_owned());
            axum::Json(serde_json::json!({
                "id":"990000000000000777","channel_id":thread.to_string(),"content":"",
                "author":{"id":CURRENT_BOT_ID.to_string(),"username":"bot","discriminator":"0001","avatar":null},
                "timestamp":"2026-10-01T00:00:00+00:00","edited_timestamp":null,"tts":false,
                "mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],
                "embeds":[],"pinned":false,"type":0
            }))
        } else if standalone_bot.is_some() && uri.path().ends_with(&format!("/channels/{parent}/messages/{thread}")) {
            std::future::pending().await
        } else if uri.path().ends_with("/threads/active") {
            axum::Json(threads)
        } else if uri.path().ends_with(&format!("/channels/{parent}")) {
            axum::Json(serde_json::json!({"id":parent.to_string(),"guild_id":"42","name":"home","type":0}))
        } else if uri.path().contains("/channels/") {
            let id = uri.path().rsplit('/').next().unwrap();
            axum::Json(serde_json::json!({"id":id,"parent_id":parent.to_string(),"owner_id":standalone_bot.map(|bot|bot.to_string()),"guild_id":"42","name":"thread","type":11}))
        } else {
            axum::Json(serde_json::json!([guild]))
        }
    });
    let (http, server) = serve_discord_api(app).await;
    (http, server, posts)
}

#[cfg(test)]
async fn serve_discord_api(
    app: axum::Router,
) -> (Arc<serenity::Http>, tokio::task::JoinHandle<()>) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let http = Arc::new(
        serenity::HttpBuilder::new("fixture")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build(),
    );
    (http, server)
}

#[tokio::test(flavor = "current_thread")]
async fn agy_active_thread_inherits_parent_and_recovers_attachment_only_input_pg() {
    if !crate::services::tui_o::cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::agy_active_thread_inherits_parent_and_recovers_attachment_only_input_pg"
    )) {
        return;
    }
    let root = scoped_runtime_root();
    let parent = 10_203_002;
    let thread = ChannelId::new(message_id_with_age(1, Duration::from_secs(30 * 3600)).get());
    write_role_map(
        root.path(),
        &ProviderKind::Antigravity,
        ChannelId::new(parent),
    );
    let _boot = agy_boot(parent, "book");
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agy_attachment",
        "agy attachment",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let mut shared = super::super::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Antigravity;
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    let archived = ChannelId::new(10_203_003);
    let pending = message_id_with_age(4, Duration::from_secs(3700));
    write_checkpoint(root.path(), &provider, archived, pending.get() - 1);
    let (http, server) = active_agy_thread(parent, thread).await;
    let mut msg = discord_message(
        thread,
        message_id_with_age(2, Duration::from_secs(3600)),
        HUMAN_ID,
        false,
        "",
    );
    msg.attachments.push(serde_json::from_value(serde_json::json!({
        "id":"99","filename":"note.txt","size":10,"url":"https://example.invalid/note.txt","proxy_url":"https://example.invalid/note.txt"
    })).unwrap());
    shared.settings.write().await.owner_user_id = Some(HUMAN_ID);
    super::super::input::start::TEST_DOWNLOADS.with(|served| {
        served
            .borrow_mut()
            .insert(msg.attachments[0].url.clone(), b"attachment".to_vec());
    });
    let mid = ids::message_id(msg.id);
    let old = message_id_with_age(3, Duration::from_secs(4000));
    let mut messages = (1..=50)
        .map(|n| {
            discord_message(
                thread,
                message_id_with_age(n, Duration::from_secs(600 + n)),
                CURRENT_BOT_ID,
                true,
                "noise",
            )
        })
        .collect::<Vec<_>>();
    messages.extend([
        msg,
        discord_message(thread, old, HUMAN_ID, false, "before first scan"),
        discord_message(archived, pending, HUMAN_ID, false, "archived"),
    ]);
    let mut fake = TestCatchUpApi::new(messages);
    fake.http = Some(http);
    run_catch_up_sweep(CatchUpDeps::new(&fake, &shared, &provider)).await;
    server.abort();
    assert!(
        queued_sources(&shared, ChannelId::new(parent))
            .await
            .is_empty()
    );
    assert_eq!(queued_sources(&shared, thread).await, [old, mid]);
    let mailbox =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, thread).await;
    assert_eq!(
        mailbox
            .iter()
            .map(|item| item.pending_uploads.len())
            .sum::<usize>(),
        1
    );
    assert_eq!(queued_sources(&shared, archived).await, [pending]);
    pool.close().await;
    db.drop().await;
    assert!(fake.dead_letters.lock().unwrap().is_empty());
    assert!(fake.expired.lock().unwrap().is_empty());
}

#[cfg(test)]
pub(in crate::services::chat) fn forwarded_inputs(
    mut base: serenity::Message,
) -> Vec<serenity::Message> {
    use base64::Engine;
    use serde_json::json;
    let url = "https://cdn.discordapp.com/attachments/11393/99/photo.png";
    let png = base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
    let photo = json!({"id":"99","filename":"photo.png","size":png.len(),"content_type":"image/png","url":url,"proxy_url":url});
    super::super::input::start::TEST_DOWNLOADS.with(|map| map.borrow_mut().insert(url.into(), png));
    base.content.clear();
    base.message_reference = Some(
        serde_json::from_value(json!({"type":1,"channel_id":"11393","message_id":"92"})).unwrap(),
    );
    [
        ("/clear\n!stop <@9001>", vec![]),
        ("사진", vec![photo]),
        ("", vec![]),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (text, files))| {
        let mut msg = base.clone();
        msg.id = serenity::MessageId::new(base.id.get() + i as u64);
        if i != 2 {
            msg.message_snapshots.push(
                serde_json::from_value(json!({
                    "type":0,"timestamp":msg.timestamp,"content":text,"mentions":[],
                    "attachments":files,"embeds":[]
                }))
                .unwrap(),
            );
        }
        msg
    })
    .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn catch_up_requires_direct_mention_in_channel_and_thread() {
    use super::super::{channel_runs_turn, session_runtime::remember_thread_parent_for_tests};
    let parent = ChannelId::new(9_307_001);
    let thread = ChannelId::new(9_307_002);
    remember_thread_parent_for_tests(thread, parent);
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        for (channel, phase2) in [
            (parent, false),
            (parent, true),
            (thread, false),
            (thread, true),
        ] {
            let root = scoped_runtime_root();
            #[cfg(unix)]
            let _ready = super::fixtures::ready_for_recovery_tests(channel);
            let mut shared = super::super::make_shared_data_for_tests();
            Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
            {
                let mut settings = shared.settings.write().await;
                settings.owner_user_id = Some(HUMAN_ID);
                settings.require_mention_channel_ids.push(parent.get());
            }
            let id = |n| message_id_with_age(n, Duration::from_secs(30));
            let anchor = discord_message(channel, id(1), CURRENT_BOT_ID, true, "이전 응답");
            write_checkpoint(root.path(), &provider, channel, anchor.id.get());
            let human = |n, text: &str| discord_message(channel, id(n), HUMAN_ID, false, text);
            let plain = human(2, "사람끼리 대화");
            let quoted = forwarded_inputs(human(3, "")).remove(0);
            let direct = human(4, &format!("<@{CURRENT_BOT_ID}> 요청"));
            let history = |mut messages: Vec<serenity::Message>| {
                if phase2 {
                    messages.push(anchor.clone());
                    TestCatchUpApi::new(Vec::new()).with_phase2_messages(messages)
                } else {
                    TestCatchUpApi::new(messages)
                }
            };
            let api = history(vec![quoted, plain]);
            run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;
            assert!(
                queued_sources(&shared, channel).await.is_empty(),
                "{provider:?} {channel} phase2={phase2}"
            );
            assert!(!channel_runs_turn(&shared, channel).await);

            let mut pending = HashSet::new();
            if !phase2 {
                let mut unknown = history(vec![direct.clone()]);
                unknown.current_user_id = None;
                run_catch_up_sweep(CatchUpDeps::new(&unknown, &shared, &provider)).await;
                assert!(queued_sources(&shared, channel).await.is_empty());
                assert!(shared.catch_up_retry_pending.contains_key(&channel));
                pending.insert(channel);
            }
            for _ in 0..2 {
                let api = history(vec![direct.clone()]);
                run_catch_up_sweep(
                    CatchUpDeps::new(&api, &shared, &provider)
                        .with_pending_retry_channels(&pending),
                )
                .await;
                assert_eq!(
                    queued_sources(&shared, channel).await,
                    [ids::message_id(direct.id)],
                    "{provider:?} {channel} phase2={phase2}"
                );
                pending.clear();
            }
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn forwarded_inputs_recovered_once_pg() {
    let root = scoped_runtime_root();
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "forwarded",
        "forwarded inputs",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let shared = super::super::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    shared.settings.write().await.owner_user_id = Some(HUMAN_ID);
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(8_113_930);
    #[cfg(unix)]
    let _ready = crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel);
    let bot = message_id_with_age(1, Duration::from_secs(120));
    write_checkpoint(root.path(), &provider, channel, bot.get());
    let messages = forwarded_inputs(discord_message(
        channel,
        message_id_with_age(2, Duration::from_secs(30)),
        HUMAN_ID,
        false,
        "",
    ));
    let mut history: Vec<_> = messages.iter().rev().cloned().collect();
    history.push(discord_message(
        channel,
        bot,
        CURRENT_BOT_ID,
        true,
        "previous response",
    ));
    let api = TestCatchUpApi::new(Vec::new()).with_phase2_messages(history);
    for _ in 0..2 {
        run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;
    }
    let rows =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel).await;
    pool.close().await;
    db.drop().await;
    assert_eq!(rows.len(), 3);
    for (row, msg) in rows.iter().zip(messages) {
        assert_eq!(row.message_id.get(), msg.id.get());
        assert_eq!(row.author_id.get(), msg.author.id.get());
        assert!(row.text.contains("전달한 글"));
    }
    assert!(rows[0].text.contains("> /clear\n> !stop <@9001>"));
    assert!(rows[1].text.contains("사진"));
    assert_eq!(rows[1].pending_uploads.len(), 1);
    assert!(rows[2].text.contains("읽을 수 없"));
}

#[tokio::test]
async fn catch_up_stops_scanning_only_a_confirmed_deleted_thread() {
    use crate::services::chat::bot_runtime::{
        advance_last_message_checkpoint, persist_last_message_checkpoints,
    };
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    for (status, code, message, deleted) in [
        (404, 10003, "Unknown Channel", true),
        (403, 50001, "Missing Access", false),
        (403, 50013, "Missing Access", false),
        (500, 10003, "Unknown Channel", false),
    ] {
        let root = scoped_runtime_root();
        let shared = super::super::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel = ChannelId::new(8_714_090);
        advance_last_message_checkpoint(
            &shared,
            &provider,
            channel,
            message_id_with_age(1, Duration::from_secs(30)),
        );
        let mock = MockDiscord::start_with(Arc::new(move |_, _| {
            Some((
                status,
                serde_json::json!({"code": code, "message": message}),
            ))
        }))
        .await;
        let mut api = TestCatchUpApi::new(Vec::new());
        api.fetch_http = Some(mock.http.clone());
        let sweep = || run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider));
        sweep().await;
        let first = mock.calls_for(channel.get()).len();
        assert!(first > 0);
        assert_eq!(
            checkpoint_path(root.path(), &provider, channel).exists(),
            !deleted
        );
        persist_last_message_checkpoints(&shared, &provider);
        sweep().await;
        assert_eq!(
            mock.calls_for(channel.get()).len() == first,
            deleted,
            "{status}/{code}"
        );
    }
}
